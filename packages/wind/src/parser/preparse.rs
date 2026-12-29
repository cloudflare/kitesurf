// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Zero-AST preparser for deferred function bodies.

use smallvec::SmallVec;

use super::ast::Range;
use super::decl_scope::FEW_NAMES;
use super::pattern::{BoundName, FormalParams};
use super::skip_scan::is_immediately_invoked;
use super::{FuncContext, PError, PResult, Parser};
use crate::error::Span;
use crate::small_map::SmallSet;

#[cfg(test)]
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
pub(crate) enum PreparseOutcome {
    Skipped {
        had_use_strict: bool,
        body_span: Span,
    },
    Fallback,
    SkipOuter,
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum Lhs {
    Ident,
    Eval,
    Arguments,
    Member,
    Destruct,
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


fn is_assignable_lhs(lhs: Lhs, strict: bool) -> bool {
    matches!(lhs, Lhs::Ident | Lhs::Member)
        || (!strict && matches!(lhs, Lhs::Eval | Lhs::Arguments))
}

fn is_binary_op(kind: TokenKind, allow_in: bool) -> bool {
}

    atoms: &crate::atom::AtomTable,
    lex: &[BoundName],
    vars: &[Atom],
    extra: &[BoundName],
) -> PResult<()> {
    let mut extra_set: SmallSet<Atom> = SmallSet::default();
    }
    let mut var_set: SmallSet<Atom> = SmallSet::default();
    }
    let mut seen: SmallSet<Atom> = SmallSet::default();
    for &(atom, span) in lex {
            return Err(super::messages::redeclared(atoms, atom, span));
        }
    }
    Ok(())
}

impl Parser<'_> {
    /// Attempts zero-AST preparsing of a function body, falling back to full parsing when needed.
    pub(crate) fn parse_or_preparse_body(
        &mut self,
        start: u32,
        params: &FormalParams,
        name: Option<(Atom, Span)>,
        let min = self.preparse_min_bytes;
        let rem = self
            .source
            .len()
            .saturating_sub(self.cur.span.start as usize);
        if min == 0
            || self.decode_surrogates
            || rem < min as usize
            TryPreparse::SkipOuter => false,
            TryPreparse::DepthLimit | TryPreparse::Fallback => true,
        // after a fallback or depth bailout while preserving preparsing for later siblings.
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
        #[cfg(test)]
        PREPARSE_WORK.with(|c| c.set((c.get().0, c.get().1 + 1)));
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
            outcome => {
                Ok(match outcome {
                    PreparseOutcome::DepthLimit => TryPreparse::DepthLimit,
                    PreparseOutcome::Fallback => TryPreparse::Fallback,
                    PreparseOutcome::Skipped { .. } => TryPreparse::SkipOuter,
                })
            }
        }
    }

        self.arrow_cache.clear_scans();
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
        };
        let Some(had_use_strict) = self.pp_body_stmts(&mut pp, &params.names)? else {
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
