// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Zero-AST preparser for deferred function bodies.

use smallvec::SmallVec;

use super::ast::Range;
use super::lexer::{Kw, Punct, TokenKind};
use super::pattern::{BoundName, FormalParams};
use super::skip_scan::is_immediately_invoked;
use super::{FuncContext, PError, PResult, Parser};
use crate::atom::{Atom, AtomTable};
use crate::error::Span;

pub(super) const MIN_PREPARSE_SOURCE: usize = 98_304;
pub(super) const MIN_PREPARSE_INDIRECT_EVAL_SOURCE: usize = 8_192;
const LARGE_PREPARSE_MIN_BYTES: u32 = 64;

#[inline]
pub(crate) fn effective_min_bytes(min: u32, source_len: usize, in_indirect_eval: bool) -> u32 {
    let min_source = if in_indirect_eval {
        MIN_PREPARSE_INDIRECT_EVAL_SOURCE
    } else {
        MIN_PREPARSE_SOURCE
    };
    if min <= 1 {
        min
    } else if source_len < min_source {
        0
    } else {
        min.min(LARGE_PREPARSE_MIN_BYTES)
    }
}

#[inline]
pub(crate) fn rules_min_bytes(rules: &super::EvalRules, source_len: usize) -> u32 {
    if rules.decode_surrogates {
        0
    } else {
        effective_min_bytes(rules.preparse_min_bytes, source_len, rules.in_indirect_eval)
    }
}

/// Preserves `policy.min_bytes` for nested deferred entries instead of clamping to 64 bytes,
/// so small helpers inside large deferred wrappers do not allocate `LazyCompilerSnapshot`s.
#[inline]
pub(crate) fn entry_min_bytes(
    rules: &super::EvalRules,
    source_len: usize,
    nested_only: bool,
) -> u32 {
    if !nested_only {
        return rules_min_bytes(rules, source_len);
    }
    if rules.decode_surrogates || rules.preparse_min_bytes == 0 {
        0
    } else if rules.preparse_min_bytes == 1 {
        1
    } else if source_len < MIN_PREPARSE_SOURCE {
        0
    } else {
        rules.preparse_min_bytes
    }
}

/// Parses a deferred function slice while allowing zero-AST preparsing only for nested
/// child functions (`lazy_depth > 2`), so the deferred root body itself always builds AST.
pub(crate) fn parse_lazy_entry_rules(
    source: &str,
    atoms: &mut AtomTable,
    strict: bool,
    rules: super::EvalRules,
) -> Result<super::ast::Program, crate::error::JsError> {
    super::parse_script_inner(source, atoms, strict, rules, true).map_err(PError::into_inner)
}

pub(crate) enum PreparseOutcome {
    Skipped {
        had_use_strict: bool,
        body_span: Span,
    },
    Fallback,
    DepthLimit,
}

enum TryPreparse {
    Skipped {
        had_use_strict: bool,
        body_span: Span,
        skip_refs: bool,
    },
    Fallback,
    DepthLimit,
}

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
enum Lhs {
    Ident,
    Eval,
    Arguments,
    Member,
    Destruct,
    DefaultTarget,
    Other,
}

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
enum PpUnary {
    Bail,
    Unary,
    Ident,
    Eval,
    Arguments,
    Member,
    Destruct,
    DefaultTarget,
    Other,
}

impl PpUnary {
    #[inline(always)]
    fn from_lhs(lhs: Lhs) -> Self {
        match lhs {
            Lhs::Ident => Self::Ident,
            Lhs::Eval => Self::Eval,
            Lhs::Arguments => Self::Arguments,
            Lhs::Member => Self::Member,
            Lhs::Destruct => Self::Destruct,
            Lhs::DefaultTarget => Self::DefaultTarget,
            Lhs::Other => Self::Other,
        }
    }

    #[inline(always)]
    fn into_lhs(self) -> Option<(Lhs, bool)> {
        match self {
            Self::Bail => None,
            Self::Unary => Some((Lhs::Other, true)),
            Self::Ident => Some((Lhs::Ident, false)),
            Self::Eval => Some((Lhs::Eval, false)),
            Self::Arguments => Some((Lhs::Arguments, false)),
            Self::Member => Some((Lhs::Member, false)),
            Self::Destruct => Some((Lhs::Destruct, false)),
            Self::DefaultTarget => Some((Lhs::DefaultTarget, false)),
            Self::Other => Some((Lhs::Other, false)),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
enum PpArrow {
    NotArrow,
    Bail,
    Other,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BindMode {
    Var,
    Let,
    Const,
    Param,
}

struct PpState {
    vars: SmallVec<[Atom; 16]>,
    labels: SmallVec<[(Atom, bool); 4]>,
    label_base: usize,
    depth_exceeded: bool,
    error: Option<PError>,
}

impl PpState {
    #[cold]
    #[inline(never)]
    fn fail_none(&mut self, err: PError) -> Option<Lhs> {
        self.error = Some(err);
        None
    }

    #[cold]
    #[inline(never)]
    fn fail_false(&mut self, err: PError) -> bool {
        self.error = Some(err);
        false
    }

    #[cold]
    #[inline(never)]
    fn fail_arrow(&mut self, err: PError) -> PpArrow {
        self.error = Some(err);
        PpArrow::Bail
    }
}

struct FnSave {
    strict: bool,
    ctx: FuncContext,
    allow_in: bool,
    mentions_arguments: bool,
    mentions_new_target: bool,
    has_var: bool,
}

macro_rules! pp {
    ($e:expr) => {
        if !$e? {
            return Ok(false);
        }
    };
}

macro_rules! pp_guard {
    ($cond:expr, $ret:expr) => {
        if $cond {
            return $ret;
        }
    };
}

mod class;
mod expr;
mod function;
mod literal;
mod prescan;
mod stmt;

use prescan::*;

#[inline]
fn is_assignable_lhs(lhs: Lhs, strict: bool) -> bool {
    matches!(lhs, Lhs::Ident | Lhs::Member)
        || (!strict && matches!(lhs, Lhs::Eval | Lhs::Arguments))
}

#[inline]
fn is_destruct_elem(lhs: Lhs, strict: bool) -> bool {
    is_assignable_lhs(lhs, strict) || matches!(lhs, Lhs::Destruct | Lhs::DefaultTarget)
}

#[inline]
fn is_binary_op(kind: TokenKind, allow_in: bool) -> bool {
    match kind {
        TokenKind::Punct(
            Punct::QuestionQuestion
            | Punct::OrOr
            | Punct::AndAnd
            | Punct::BitOr
            | Punct::BitXor
            | Punct::BitAnd
            | Punct::EqEq
            | Punct::Neq
            | Punct::EqEqEq
            | Punct::NeqEq
            | Punct::Lt
            | Punct::Le
            | Punct::Gt
            | Punct::Ge
            | Punct::Shl
            | Punct::Shr
            | Punct::Ushr
            | Punct::Plus
            | Punct::Minus
            | Punct::Star
            | Punct::Slash
            | Punct::Percent
            | Punct::StarStar,
        ) => true,
        TokenKind::Keyword(Kw::Instanceof) => true,
        TokenKind::Keyword(Kw::In) => allow_in,
        _ => false,
    }
}

fn check_lex(
    atoms: &crate::atom::AtomTable,
    lex: &[BoundName],
    vars: &[Atom],
    extra: &[BoundName],
) -> PResult<()> {
    for (i, &(atom, span)) in lex.iter().enumerate() {
        if lex[..i].iter().any(|&(o, _)| o == atom)
            || extra.iter().any(|&(o, _)| o == atom)
            || vars.contains(&atom)
        {
            return Err(super::messages::redeclared(atoms, atom, span));
        }
    }
    Ok(())
}

impl Parser<'_> {
    #[inline]
    fn pp_enter(&mut self, pp: &mut PpState, step: u32) -> bool {
        if self.try_push_depth_by(step) {
            true
        } else {
            pp.depth_exceeded = true;
            false
        }
    }

    /// Attempts zero-AST preparsing of a function body, falling back to full parsing when needed.
    pub(crate) fn parse_or_preparse_body(
        &mut self,
        start: u32,
        is_async: bool,
        is_generator: bool,
        params: &FormalParams,
        name: Option<(Atom, Span)>,
        can_be_iife: bool,
    ) -> PResult<(Range, bool, Span, bool, bool)> {
        let min = self.preparse_min_bytes;
        let rem = self
            .source
            .len()
            .saturating_sub(self.cur.span.start as usize);
        if min == 0
            || (self.preparse_nested_only && self.lazy_depth <= 2)
            || self.decode_surrogates
            || is_async
            || is_generator
            || rem < min as usize
            || !self.at_punct(Punct::LBrace)
            || self.has_dynamic
            || self.has_with
            || self.has_direct_eval
            || self.has_private
        {
            let (body, strict, span) = self.parse_function_body_block()?;
            return Ok((body, strict, span, false, false));
        }
        let disable_nested = match self.try_preparse_body(start, min, params, name, can_be_iife)? {
            TryPreparse::Skipped {
                had_use_strict,
                body_span,
                skip_refs,
            } => return Ok((Range::EMPTY, had_use_strict, body_span, true, skip_refs)),
            TryPreparse::DepthLimit => true,
            TryPreparse::Fallback => false,
        };
        // Disabling preparsing for this body avoids quadratic re-preparsing of inner functions
        // after a depth bailout while preserving preparsing for later sibling functions.
        let saved_min = self.preparse_min_bytes;
        if disable_nested {
            self.preparse_min_bytes = 0;
        }
        let result = self.parse_function_body_block();
        self.preparse_min_bytes = saved_min;
        let (body, strict, span) = result?;
        Ok((body, strict, span, false, false))
    }

    #[inline(never)]
    fn try_preparse_body(
        &mut self,
        start: u32,
        min: u32,
        params: &FormalParams,
        name: Option<(Atom, Span)>,
        can_be_iife: bool,
    ) -> PResult<TryPreparse> {
        let prev = prev_punct_before_fn(self.source, start);
        if prev == PrevPunct::Immediate
            || (min > 1 && prev == PrevPunct::NumericColon)
            || !prescan_should_preparse(
                self.source,
                self.cur.span.start as usize,
                min as usize,
                can_be_iife && prev != PrevPunct::ColonOrComma,
            )
        {
            return Ok(TryPreparse::Fallback);
        }
        let cp = self.checkpoint();
        let skip_refs = !self.is_module
            && !self.in_direct_eval
            && !self.ctx.in_arrow
            && !self.ctx.allow_super
            && !(can_be_iife && name.is_some())
            && self.lazy_depth == 2
            && self.var_scopes.depth() == 2;
        let saved_lazy_depth = self.lazy_depth;
        if skip_refs {
            self.lazy_depth = 0;
        }
        let outcome = self.preparse_function_body(params, name, can_be_iife);
        self.lazy_depth = saved_lazy_depth;
        if self.safe_depth > self.floor {
            self.clamp_safe_depth();
        }
        match outcome? {
            PreparseOutcome::Skipped {
                had_use_strict,
                body_span,
            } if body_span.end - body_span.start >= min
                && !is_immediately_invoked(self.source, body_span.end as usize)
                && !self.has_dynamic
                && !self.has_with
                && !self.has_direct_eval
                && !self.has_private =>
            {
                Ok(TryPreparse::Skipped {
                    had_use_strict,
                    body_span,
                    skip_refs,
                })
            }
            PreparseOutcome::DepthLimit => {
                self.restore_checkpoint(cp);
                Ok(TryPreparse::DepthLimit)
            }
            _ => {
                self.restore_checkpoint(cp);
                Ok(TryPreparse::Fallback)
            }
        }
    }

    pub(crate) fn preparse_function_body(
        &mut self,
        params: &FormalParams,
        _name: Option<(Atom, Span)>,
        _is_arrow: bool,
    ) -> PResult<PreparseOutcome> {
        if !self.at_punct(Punct::LBrace) {
            return Ok(PreparseOutcome::Fallback);
        }
        let open = self.bump()?;
        self.var_scopes.push();
        let mut pp = PpState {
            vars: SmallVec::new(),
            labels: SmallVec::new(),
            label_base: 0,
            depth_exceeded: false,
            error: None,
        };
        let Some(had_use_strict) = self.pp_body_stmts(&mut pp, &params.names)? else {
            if let Some(err) = pp.error {
                return Err(err);
            }
            return Ok(if pp.depth_exceeded {
                PreparseOutcome::DepthLimit
            } else {
                PreparseOutcome::Fallback
            });
        };
        let close = self.expect_punct(Punct::RBrace)?;
        Ok(PreparseOutcome::Skipped {
            had_use_strict,
            body_span: Span::new(open.start, close.end),
        })
    }
}

#[cfg(test)]
#[path = "preparse_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "preparse/depth_tests.rs"]
mod depth_tests;

#[cfg(test)]
#[path = "preparse/sibling_tests.rs"]
mod sibling_tests;

#[cfg(test)]
#[path = "preparse/argument_list_tests.rs"]
mod argument_list_tests;
