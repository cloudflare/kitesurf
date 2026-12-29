// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Zero-AST preparser for deferred function bodies.

use alloc::string::String;
use alloc::vec::Vec;
#[cfg(test)]
use std::thread_local;

use smallvec::SmallVec;

use super::ast::Range;
use super::decl_scope::FEW_NAMES;
use super::lexer::{Punct, TokenKind};
use super::pattern::{BoundName, FormalParams};
use super::skip_scan::is_immediately_invoked;
use super::{FuncContext, PError, PResult, Parser};
use crate::atom::{Atom, AtomTable};
use crate::error::Span;
use crate::small_map::SmallSet;

pub(crate) const MIN_PREPARSE_SOURCE: usize = 98_304;
pub(super) const MIN_PREPARSE_INDIRECT_EVAL_SOURCE: usize = 8_192;
const LARGE_PREPARSE_MIN_BYTES: u32 = 32;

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

/// Preserves `policy.min_bytes` for nested deferred entries instead of clamping to 32 bytes,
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
#[cfg(test)]
pub(crate) fn parse_lazy_entry_rules(
    source: &str,
    atoms: &mut AtomTable,
    strict: bool,
    rules: super::EvalRules,
) -> Result<super::ast::Program, crate::error::JsError> {
    parse_lazy_entry_rules_with_scratch(source, atoms, strict, rules, None)
}

pub(crate) fn parse_lazy_entry_rules_with_scratch(
    source: &str,
    atoms: &mut AtomTable,
    strict: bool,
    rules: super::EvalRules,
    arena: Option<super::ast::AstArena>,
) -> Result<super::ast::Program, crate::error::JsError> {
    super::parse_script_inner_with_scratch(source, atoms, strict, rules, true, arena)
        .map_err(PError::into_inner)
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
    SkipOuter,
    Fallback,
    DepthLimit,
}

#[cfg(test)]
thread_local! {
    static PREPARSE_WORK: std::cell::Cell<(usize, usize)> = const { std::cell::Cell::new((0, 0)) };
}

#[cfg(test)]
pub(super) fn add_prescan_bytes(n: usize) {
    PREPARSE_WORK.with(|c| c.set((c.get().0 + n, c.get().1)));
}

#[cfg(test)]
pub(super) fn take_preparse_work() -> (usize, usize) {
    PREPARSE_WORK.with(|c| c.replace((0, 0)))
}

/// Preparser rollback state: it omits arena and labels because `preparse_function_body`
/// never mutates them, so restoring only lexer and lazy fields is enough.
#[derive(Clone, Copy)]
struct PreparseMark {
    lexer: super::lexer::LexerState,
    cur: super::lexer::Token,
    prev_end: u32,
    depth: u32,
    ctx: FuncContext,
    flags: u16,
    lazy_depth: u16,
    lazy_scopes_len: u16,
    lazy_refs_len: u32,
    lazy_declared_len: u32,
    lazy_vars_len: u32,
    lazy_top_flags: u8,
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
    vars: SmallVec<[Atom; 8]>,
    labels: Vec<(Atom, bool)>,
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
    mentions_super: bool,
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

#[inline(always)]
fn is_assignable_lhs(lhs: Lhs, strict: bool) -> bool {
    matches!(lhs, Lhs::Ident | Lhs::Member)
        || (!strict && matches!(lhs, Lhs::Eval | Lhs::Arguments))
}

#[inline]
fn is_destruct_elem(lhs: Lhs, strict: bool) -> bool {
    is_assignable_lhs(lhs, strict) || matches!(lhs, Lhs::Destruct | Lhs::DefaultTarget)
}

#[inline(always)]
fn is_binary_op(kind: TokenKind, allow_in: bool) -> bool {
    kind.is_binary_op(allow_in)
}

#[cold]
#[inline(never)]
#[optimize(size)]
fn check_lex_large(
    atoms: &crate::atom::AtomTable,
    lex: &[BoundName],
    vars: &[Atom],
    extra: &[BoundName],
) -> PResult<()> {
    let mut extra_set: SmallSet<Atom> = SmallSet::default();
    if extra.len() > FEW_NAMES {
        for &(atom, _) in extra {
            extra_set.insert(atom);
        }
    }
    let mut var_set: SmallSet<Atom> = SmallSet::default();
    if vars.len() > FEW_NAMES {
        for &atom in vars {
            var_set.insert(atom);
        }
    }
    let mut seen: SmallSet<Atom> = SmallSet::default();
    for &(atom, span) in lex {
        let in_extra = if extra.len() > FEW_NAMES {
            extra_set.contains(&atom)
        } else {
            extra.iter().any(|&(o, _)| o == atom)
        };
        let in_vars = if vars.len() > FEW_NAMES {
            var_set.contains(&atom)
        } else {
            vars.contains(&atom)
        };
        if !seen.insert(atom) || in_extra || in_vars {
            return Err(super::messages::redeclared(atoms, atom, span));
        }
    }
    Ok(())
}

fn check_lex(
    atoms: &crate::atom::AtomTable,
    lex: &[BoundName],
    vars: &[Atom],
    extra: &[BoundName],
) -> PResult<()> {
    if lex.is_empty() {
        return Ok(());
    }
    if lex.len() > FEW_NAMES {
        return check_lex_large(atoms, lex, vars, extra);
    }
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
            TryPreparse::SkipOuter => false,
            TryPreparse::DepthLimit | TryPreparse::Fallback => true,
        };
        // Disabling preparsing for this body avoids quadratic re-preparsing of inner functions
        // after a fallback or depth bailout while preserving preparsing for later siblings.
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
        if prev == PrevPunct::Immediate || (min > 1 && prev == PrevPunct::NumericColon) {
            return Ok(TryPreparse::SkipOuter);
        }
        if !prescan_should_preparse(
            self.source,
            self.cur.span.start as usize,
            min as usize,
            can_be_iife && prev != PrevPunct::ColonOrComma,
            &mut self.brace_ends,
        ) {
            return Ok(TryPreparse::SkipOuter);
        }
        let skip_refs = !self.is_module
            && !self.in_direct_eval
            && !self.ctx.in_arrow
            && !self.ctx.allow_super
            && !(can_be_iife && name.is_some())
            && self.lazy_depth == 2
            && self.var_scopes.depth() == 2;
        let mark = self.mark_preparse(skip_refs);
        let saved_lazy_depth = self.lazy_depth;
        let saved_lazy_user = self.lazy_user;
        if skip_refs {
            self.lazy_depth = 0;
            self.lazy_user = 0;
        }
        #[cfg(test)]
        PREPARSE_WORK.with(|c| c.set((c.get().0, c.get().1 + 1)));
        let outcome = self.preparse_function_body(params, name, can_be_iife);
        self.lazy_depth = saved_lazy_depth;
        self.lazy_user = saved_lazy_user;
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
            outcome => {
                self.restore_preparse_mark(mark, skip_refs);
                Ok(match outcome {
                    PreparseOutcome::DepthLimit => TryPreparse::DepthLimit,
                    PreparseOutcome::Fallback => TryPreparse::Fallback,
                    PreparseOutcome::Skipped { .. } => TryPreparse::SkipOuter,
                })
            }
        }
    }

    fn mark_preparse(&self, skip_refs: bool) -> PreparseMark {
        let flags = u16::from(self.strict)
            | (u16::from(self.allow_in) << 1)
            | (u16::from(self.mentions_arguments) << 2)
            | (u16::from(self.mentions_new_target) << 3)
            | (u16::from(self.mentions_super) << 4)
            | (u16::from(self.has_direct_eval) << 5)
            | (u16::from(self.has_var) << 6)
            | (u16::from(self.has_dynamic) << 7)
            | (u16::from(self.has_with) << 8)
            | (u16::from(self.has_private) << 9);
        let (lazy_scopes_len, lazy_refs_len, lazy_declared_len, lazy_vars_len, lazy_top_flags) =
            if skip_refs {
                (0, 0, 0, 0, 0)
            } else {
                self.lazy_lens()
            };
        PreparseMark {
            lexer: self.lexer.state(),
            cur: self.cur,
            prev_end: self.prev_end,
            depth: self.depth,
            ctx: self.ctx,
            flags,
            lazy_depth: self.lazy_depth as u16,
            lazy_scopes_len,
            lazy_refs_len,
            lazy_declared_len,
            lazy_vars_len,
            lazy_top_flags,
        }
    }

    #[cold]
    #[inline(never)]
    fn restore_preparse_mark(&mut self, mark: PreparseMark, skip_refs: bool) {
        self.lexer.restore(mark.lexer);
        self.cur = mark.cur;
        self.prev_end = mark.prev_end;
        self.depth = mark.depth;
        self.clamp_safe_depth();
        self.arrow_cache.clear_scans();
        self.ctx = mark.ctx;
        let flags = mark.flags;
        self.strict = flags & 1 != 0;
        self.allow_in = flags & 2 != 0;
        self.mentions_arguments = flags & 4 != 0;
        self.mentions_new_target = flags & 8 != 0;
        self.mentions_super = flags & 16 != 0;
        self.has_direct_eval = flags & 32 != 0;
        self.has_var = flags & 64 != 0;
        self.has_dynamic = flags & 128 != 0;
        self.has_with = flags & 256 != 0;
        self.has_private = flags & 512 != 0;
        if !skip_refs {
            self.restore_lazy_checkpoint(
                u32::from(mark.lazy_depth),
                mark.lazy_scopes_len as usize,
                mark.lazy_refs_len as usize,
                mark.lazy_declared_len as usize,
                mark.lazy_vars_len as usize,
                mark.lazy_top_flags,
            );
        }
    }

    #[cold]
    #[inline(never)]
    #[optimize(size)]
    pub(super) fn escaped_key_text(&self, span: Span) -> Option<String> {
        if self.cur.kind == TokenKind::IdentEsc {
            return super::lexer::decode_identifier(self.source, span).ok();
        }
        let mut arena = super::ast::AstArena::new();
        let id = super::lexer::decode_string(&mut arena, self.source, span, self.strict, false);
        Some(arena.strings.to_lossy_string(id.ok()?))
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
        let mut pp = PpState {
            vars: SmallVec::new(),
            labels: Vec::new(),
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

#[cfg(test)]
#[path = "preparse/skip_frames_tests.rs"]
mod skip_frames_tests;
