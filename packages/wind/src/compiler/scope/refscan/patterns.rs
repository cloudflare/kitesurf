// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! A pattern gives its names their values from left to right, so a default can safely read the
//! names before it. Only names that something can read too early keep their checks.

use alloc::vec::Vec;

use super::{LexDecl, RefTracker, expr_references_any};
use crate::atom::Atom;
use crate::compiler::analyze::walk::visit_expr;
use crate::parser::ast::*;

/// Each name of a pattern with the position from which every reference finds its value.
type Ready = Vec<(Atom, u32)>;

struct Walk<'a> {
    arena: &'a AstArena,
    eval_atom: Atom,
    /// The end of the last expression inside the pattern. All references so far start before it,
    /// and those still to come start behind it.
    position: u32,
    ready: Ready,
}

/// Lets go of the checks of names in `pat` that nothing reads before they have a value. Without
/// this they last until the end of the declaration. `value` is what the pattern takes apart.
#[optimize(size)]
pub(super) fn drop_needless_checks(
    arena: &AstArena,
    (pat, value): (PatId, ExprId),
    plain_lex: bool,
    references: &RefTracker,
    decls: &mut [LexDecl],
    eval_atom: Atom,
) {
    let span = arena.pat(pat).span;
    let end = match value.is_none() {
        true => span.end,
        false => arena.expr(value).span.end,
    };
    // Another end belongs to a declaration that a function or another `case` may read early.
    let open = |decl: &LexDecl| decl.needs_tdz && decl.init_pos == end;
    if !decls.iter().any(open) {
        return;
    }
    if let PatKind::Ident(atom) = arena.pat(pat).kind {
        // Creating a function or arrow expression cannot call it or expose it before the binding
        // receives its value, so self-references inside the body never observe TDZ.
        if plain_lex
            && !value.is_none()
            && matches!(
                arena
                    .expr(crate::compiler::expr::unwrap_paren(arena, value))
                    .kind,
                ExprKind::Arrow(_) | ExprKind::Function(_)
            )
            && let Some(decl) = decls
                .iter_mut()
                .find(|decl| decl.atom == atom && open(decl))
        {
            decl.init_pos = span.end;
            decl.needs_tdz = references.min_start(atom) < span.end;
        }
        return;
    }
    let mut walk = Walk {
        arena,
        eval_atom,
        position: span.start,
        ready: Ready::new(),
    };
    walk.pattern(pat, value);
    for (atom, position) in walk.ready {
        let named = |decl: &&mut LexDecl| decl.atom == atom && open(decl);
        if let Some(decl) = decls.iter_mut().find(named) {
            decl.init_pos = position;
            decl.needs_tdz = references.min_start(atom) < position;
        }
    }
}

/// Whether the heritage or a computed key of a class refers to its name. Nothing else in a class
/// can run before the name has its value.
#[optimize(size)]
pub(crate) fn reads_class_name_early(
    arena: &AstArena,
    class: ClassId,
    name: Atom,
    eval_atom: Atom,
) -> bool {
    let node = &arena.classes[class.0 as usize];
    if expr_references_any(arena, node.heritage, &[name], eval_atom) {
        return true;
    }
    for elem in arena.class_elems(node.elems) {
        if let ClassElementAst::Method { key, .. } | ClassElementAst::Field { key, .. } = elem
            && let PropKey::Computed(expr) = key
            && expr_references_any(arena, *expr, &[name], eval_atom)
        {
            return true;
        }
    }
    false
}

impl Walk<'_> {
    /// Visits a pattern that takes `value` apart, which is its default if it has one.
    #[optimize(size)]
    fn pattern(&mut self, pat: PatId, value: ExprId) {
        if pat.is_none() {
            return;
        }
        let arena = self.arena;
        let first = self.ready.len();
        match &arena.pat(pat).kind {
            PatKind::Ident(atom) => self.ready.push((*atom, self.position)),
            PatKind::Array { elems } => {
                for &elem in arena.pat_items(*elems) {
                    self.pattern(elem, ExprId::NONE);
                }
            }
            PatKind::Object { props } => {
                for prop in arena.pat_props(*props) {
                    self.property(prop);
                }
            }
            PatKind::Default { pat, init } => self.pattern(*pat, *init),
            PatKind::Rest(inner) => self.pattern(*inner, ExprId::NONE),
        }
        self.run_before(first, value);
    }

    #[optimize(size)]
    fn property(&mut self, prop: &PatProp) {
        match prop {
            PatProp::KeyValue { key, value } => {
                if let PropKey::Computed(key) = key {
                    self.position = self.arena.expr(*key).span.end;
                }
                self.pattern(*value, ExprId::NONE);
            }
            PatProp::Shorthand { name, init } => {
                let first = self.ready.len();
                self.ready.push((*name, self.position));
                self.run_before(first, *init);
            }
            PatProp::Rest(rest) => self.pattern(*rest, ExprId::NONE),
        }
    }

    /// Accounts for `value`, which stands behind the names from `first` on but runs before they
    /// get their values. One that it refers to is only ready behind it.
    #[optimize(size)]
    fn run_before(&mut self, first: usize, value: ExprId) {
        if value.is_none() {
            return;
        }
        let end = self.arena.expr(value).span.end;
        let names = &mut self.ready[first..];
        let mut tracker = RefTracker::new(names.iter().map(|&(atom, _)| atom));
        visit_expr(self.arena, value, self.eval_atom, &mut tracker);
        for (atom, position) in names {
            if tracker.min_start(*atom) != u32::MAX {
                *position = end;
            }
        }
        self.position = end;
    }
}
