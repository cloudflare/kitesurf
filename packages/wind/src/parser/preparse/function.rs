// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Function and parameter zero-AST preparsing for deferred function bodies.
//! Nested functions save and restore parser state so outer restrictions survive.

use smallvec::SmallVec;

use super::super::lexer::{Kw, Punct};
use super::super::pattern::BoundName;
use super::super::{FuncContext, PResult, Parser, ScopeEnter};
use super::{BindMode, FnSave, Lhs, PpState};
use crate::atom::Atom;
use crate::error::Span;

impl Parser<'_> {
    #[inline(never)]
    #[optimize(size)]
    pub(super) fn pp_fn_decl(
        &mut self,
        pp: &mut PpState,
        lex: &mut SmallVec<[BoundName; 8]>,
        top: bool,
        is_async: bool,
    ) -> bool {
        match self.pp_fn_decl_inner(pp, lex, top, is_async) {
            Ok(ok) => ok,
            Err(err) => pp.fail_false(err),
        }
    }

    #[optimize(size)]
    fn pp_fn_decl_inner(
        &mut self,
        pp: &mut PpState,
        lex: &mut SmallVec<[BoundName; 8]>,
        top: bool,
        is_async: bool,
    ) -> PResult<bool> {
        self.expect_kw(Kw::Function)?;
        let is_generator = self.eat_punct(Punct::Star)?;
        if !self.at_ident() {
            return Ok(false);
        }
        let (atom, span) = self.parse_binding_identifier(false)?;
        if top {
            self.has_var = true;
            pp.vars.push(atom);
            self.declare_lazy_name(atom);
        } else {
            lex.push((atom, span));
        }
        self.pp_nested_fn(
            pp,
            ScopeEnter::new(self.strict, is_async, is_generator),
            Some((atom, span)),
            false,
            false,
            0,
        )
    }

    #[inline(never)]
    #[optimize(size)]
    pub(super) fn pp_fn_expr(&mut self, pp: &mut PpState, is_async: bool) -> PResult<Option<Lhs>> {
        self.expect_kw(Kw::Function)?;
        let is_generator = self.eat_punct(Punct::Star)?;
        Ok(self
            .pp_nested_fn(
                pp,
                ScopeEnter::new(self.strict, is_async, is_generator),
                None,
                true,
                false,
                0,
            )?
            .then_some(Lhs::Other))
    }

    pub(super) fn save_fn(&mut self) -> FnSave {
        FnSave {
            strict: self.strict,
            ctx: self.ctx,
            allow_in: self.allow_in,
            mentions_arguments: self.mentions_arguments,
            mentions_new_target: self.mentions_new_target,
            mentions_super: self.mentions_super,
            has_var: self.has_var,
        }
    }

    pub(super) fn restore_fn(&mut self, s: FnSave, is_arrow: bool) {
        let (ma, mnt, ms) = (
            self.mentions_arguments,
            self.mentions_new_target,
            self.mentions_super,
        );
        self.strict = s.strict;
        self.ctx = s.ctx;
        self.allow_in = s.allow_in;
        self.has_var = s.has_var;
        self.mentions_arguments = s.mentions_arguments || (is_arrow && ma);
        self.mentions_new_target = s.mentions_new_target || (is_arrow && mnt);
        self.mentions_super = s.mentions_super || (is_arrow && ms);
    }

    #[optimize(size)]
    pub(super) fn pp_nested_fn(
        &mut self,
        pp: &mut PpState,
        enter: ScopeEnter,
        mut own: Option<(Atom, Span)>,
        parse_expr_name: bool,
        is_arrow: bool,
        acc: u8,
    ) -> PResult<bool> {
        let save = self.save_fn();
        let saved_label_base = pp.label_base;
        pp.label_base = pp.labels.len();
        let fn_depth = self.lazy_depth;
        if fn_depth != 0 {
            self.enter_lazy_scope();
            if !is_arrow {
                self.declare_lazy_specials(true);
            }
            if let Some((a, _)) = own {
                self.declare_lazy_name(a);
            }
        }
        self.mentions_arguments = false;
        self.mentions_new_target = false;
        self.mentions_super = false;
        self.has_var = false;
        self.strict = enter.strict;
        self.allow_in = true;
        self.ctx = FuncContext {
            in_function: !is_arrow || save.ctx.in_function,
            class_init: is_arrow && save.ctx.class_init,
            in_generator: false,
            allow_await: false,
            await_reserved: if is_arrow {
                enter.is_async || save.ctx.await_reserved
            } else {
                enter.is_async || self.is_module
            },
            yield_reserved: if is_arrow {
                save.ctx.yield_reserved || save.ctx.in_generator
            } else {
                enter.strict || enter.is_generator
            },
            allow_super: if is_arrow {
                save.ctx.allow_super
            } else {
                enter.allow_super
            },
            allow_super_call: if is_arrow {
                save.ctx.allow_super_call
            } else {
                enter.allow_super_call
            },
            in_arrow: is_arrow,
            allow_return: true,
            ..FuncContext::default()
        };
        if parse_expr_name && self.at_ident() {
            let pair = self.parse_binding_identifier(false)?;
            self.declare_lazy_name(pair.0);
            own = Some(pair);
        }
        let (mut pnames, mut simple, mut rest) = (SmallVec::new(), true, false);
        let mut ok = self.pp_params(pp, &mut pnames, &mut simple, &mut rest, is_arrow)?;
        if (acc == 1 && !pnames.is_empty()) || (acc == 2 && (pnames.len() != 1 || rest)) {
            ok = false;
        }
        self.ctx.in_generator = !is_arrow && enter.is_generator;
        self.ctx.allow_await = enter.is_async;
        if is_arrow {
            self.ctx.await_reserved = enter.is_async || self.is_module;
            self.ctx.yield_reserved = self.strict;
        }
        let body_depth = self.lazy_depth;
        self.push_lazy_body_scope();
        let var_start = pp.vars.len();
        let mut bok = ok;
        if bok {
            if is_arrow && !self.at_punct(Punct::LBrace) {
                bok = self.pp_assign(pp, save.allow_in).is_some();
            } else if self.eat_punct(Punct::LBrace)? {
                if let Some(hs) = self.pp_body_stmts(pp, &pnames)? {
                    if hs && !simple {
                        bok = false;
                    }
                    if bok {
                        self.expect_punct(Punct::RBrace)?;
                    }
                } else {
                    bok = false;
                }
            } else {
                bok = false;
            }
        }
        if bok
            && (is_arrow || self.strict || !simple)
            && self.check_duplicate_names(&pnames, self.cur.span).is_err()
        {
            bok = false;
        }
        if bok && self.strict {
            for &(a, sp) in &pnames {
                if self.check_strict_binding_name(a, sp).is_err() {
                    bok = false;
                    break;
                }
            }
            if let Some((a, sp)) = own
                && self.check_strict_binding_name(a, sp).is_err()
            {
                bok = false;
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
        self.restore_fn(save, is_arrow);
        Ok(bok)
    }

    #[optimize(size)]
    fn pp_params(
        &mut self,
        pp: &mut PpState,
        names: &mut SmallVec<[BoundName; 8]>,
        simple: &mut bool,
        had_rest: &mut bool,
        is_arrow: bool,
    ) -> PResult<bool> {
        if is_arrow && self.at_ident() {
            let pair = self.parse_binding_identifier(false)?;
            self.declare_lazy_name(pair.0);
            names.push(pair);
            return Ok(!self.cur.line_terminator_before && self.eat_punct(Punct::Arrow)?);
        }
        self.expect_punct(Punct::LParen)?;
        while !self.at_punct(Punct::RParen) && !self.at_eof() {
            let rest = self.eat_punct(Punct::Ellipsis)?;
            if rest {
                *had_rest = true;
            }
            if rest || !self.at_ident() {
                *simple = false;
            }
            pp!(self.pp_pat(pp, names, BindMode::Param));
            if !rest && self.eat_punct(Punct::Assign)? {
                *simple = false;
                if self.pp_assign(pp, true).is_none() {
                    return Ok(false);
                }
            }
            if rest || !self.eat_punct(Punct::Comma)? {
                break;
            }
        }
        self.expect_punct(Punct::RParen)?;
        Ok(!is_arrow || (!self.cur.line_terminator_before && self.eat_punct(Punct::Arrow)?))
    }
}
