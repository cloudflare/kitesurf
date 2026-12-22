// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Variables that get their registers where they are declared. A call leaves its result where its
//! window starts, so a variable right there needs no copy of it.

use crate::atom::Atom;
use crate::compiler::emit::{Compiler, MAX_FAST_LOCAL};
use crate::compiler::expr::unwrap_paren;
use crate::compiler::scope::{
    BindingKind, LexDecl, NameList, Resolved, Visit, expr_references_any, pattern_names,
    visit_stmts,
};
use crate::error::Span;
use crate::parser::PError as JsError;
use crate::parser::ast::*;

/// Names of variables, with the kind that their declaration gives them. Nested functions recurse
/// where these are kept, so they take no room on the stack.
pub(crate) type LateNames = Vec<(Atom, BindingKind)>;

/// A variable whose declaration comes later in the scope with this index.
pub(crate) struct LateLocal {
    scope: usize,
    atom: Atom,
    kind: BindingKind,
}

/// A declaration with a call, and the first places that use or declare its name.
struct Candidate {
    atom: Atom,
    kind: BindingKind,
    start: u32,
    end: u32,
    used: u32,
    declared: u32,
}

impl Compiler<'_> {
    /// Finds the variables of a statement list that nothing can use before their declarations have
    /// run. `vars` are those of the whole function if the list is its body.
    pub(crate) fn plan_late_locals(
        &mut self,
        stmts: &[StmtId],
        lexicals: &[LexDecl],
        vars: &[(Atom, BindingKind)],
    ) -> LateNames {
        let crowded = vars.len() + lexicals.len() > usize::from(MAX_FAST_LOCAL) / 2;
        // The most used variables get the first registers, so there must be enough for all.
        if crowded || !self.knows_other_users() {
            return LateNames::new();
        }
        let mut found = self.late_candidates(stmts, lexicals, vars);
        if found.is_empty() {
            return LateNames::new();
        }
        let arena = self.arena;
        for &stmt in stmts {
            // Function declarations are compiled first, and have to know where the names are.
            if let StmtKind::FunctionDecl { func } = arena.stmt(stmt).kind {
                let names = &arena.functions[func.0 as usize].lazy_refs;
                found.retain(|candidate| !names.contains(&candidate.atom));
            }
        }
        let last = found.iter().filter(|one| one.kind == BindingKind::Var);
        if let Some(end) = last.map(|one| one.end).max() {
            found = visit_stmts(arena, stmts, end, self.atom_eval, FirstUse(found)).0;
        }
        let unused = found
            .iter()
            .filter(|one| one.used >= one.end && one.declared >= one.start);
        unused.map(|one| (one.atom, one.kind)).collect()
    }

    fn late_candidates(
        &self,
        stmts: &[StmtId],
        lexicals: &[LexDecl],
        vars: &[(Atom, BindingKind)],
    ) -> Vec<Candidate> {
        let arena = self.arena;
        let mut found: Vec<Candidate> = Vec::new();
        for &stmt in stmts {
            let StmtKind::VarDecl { kind, decls } = arena.stmt(stmt).kind else {
                continue;
            };
            // The cleanup of these belongs to the whole block and needs its registers early.
            if kind.is_using() {
                return Vec::new();
            }
            for decl in arena.declarators(decls) {
                let node = arena.pat(decl.pat);
                let PatKind::Ident(atom) = node.kind else {
                    continue;
                };
                let kind = match kind {
                    VarKind::Var => BindingKind::Var,
                    VarKind::Let => BindingKind::Let,
                    _ => BindingKind::Const,
                };
                let known = match kind {
                    BindingKind::Var => {
                        vars.contains(&(atom, kind)) && self.local_binding(atom).is_none()
                    }
                    _ => lexicals
                        .iter()
                        .any(|one| one.atom == atom && !one.needs_tdz),
                };
                let again = found.iter().any(|one| one.atom == atom);
                if again || !known || atom == self.atom_arguments || !gives_call(arena, decl.init) {
                    continue;
                }
                found.push(Candidate {
                    atom,
                    kind,
                    start: node.span.start,
                    end: arena.expr(decl.init).span.end,
                    used: u32::MAX,
                    declared: u32::MAX,
                });
            }
        }
        found
    }

    /// Remembers `names` for the scope that was opened last.
    pub(crate) fn expect_late_locals(&mut self, names: &[(Atom, BindingKind)]) {
        let ctx = self.ctx_mut();
        let scope = ctx.scopes.len().saturating_sub(1);
        let late = names
            .iter()
            .map(|&(atom, kind)| LateLocal { scope, atom, kind });
        ctx.locals.late.extend(late);
    }

    /// Gives a variable its register if it still has none. Returns whether that was so, which means
    /// that nothing can have used it yet.
    pub(crate) fn declare_late_local(&mut self, pat: PatId, span: Span) -> Result<bool, JsError> {
        let PatKind::Ident(atom) = self.arena.pat(pat).kind else {
            return Ok(false);
        };
        let ctx = self.ctx_mut();
        let scope = ctx.scopes.len().saturating_sub(1);
        let late = &mut ctx.locals.late;
        let expected = |one: &LateLocal| one.atom == atom && one.scope == scope;
        let Some(index) = late.iter().position(expected) else {
            return Ok(false);
        };
        let kind = late.swap_remove(index).kind;
        let (reg, wide) = self.alloc_local_slot(span)?;
        self.bind_local_slot(atom, kind, reg, wide, 0, false, false)?;
        Ok(true)
    }

    /// Returns the register of a declared name that can take its value without a detour. `early`
    /// says that it is written before the value is final, which nobody may notice.
    pub(crate) fn declared_register(
        &mut self,
        atom: Atom,
        early: bool,
    ) -> Result<Option<u8>, JsError> {
        let Resolved::Local {
            reg,
            kind,
            needs_tdz,
            ..
        } = self.resolve_name(atom)?
        else {
            return Ok(None);
        };
        // Any other variable can have a value before its declaration, like a parameter of a
        // function or of `catch` that a `var` names again.
        let unread = !needs_tdz && matches!(kind, BindingKind::Let | BindingKind::Const);
        Ok((!early || unread).then_some(reg))
    }

    /// The same for the variable of a loop over an iterator or over property names, which gets a
    /// new value before anyone knows whether there is one.
    pub(crate) fn head_register(&mut self, head: &ForHead) -> Result<Option<u8>, JsError> {
        let ForHead::Var(kind, decls) = head else {
            return Ok(None);
        };
        let pat = self.arena.declarators(*decls).first().map(|decl| decl.pat);
        match pat.map(|pat| &self.arena.pat(pat).kind) {
            Some(&PatKind::Ident(atom)) if !kind.is_using() => self.declared_register(atom, true),
            _ => Ok(None),
        }
    }

    /// Whether nothing can tell if the local `reg` changes before `value` is computed.
    pub(crate) fn can_change_early(&mut self, reg: u8, value: ExprId) -> bool {
        if self.in_try_statement() {
            return false;
        }
        let named = |frame: &crate::compiler::scope::ScopeFrame| {
            let bindings = frame.bindings.iter().rev();
            let mut here = bindings.filter(|one| one.reg == reg && one.wide_slot.is_none());
            here.next().map(|one| one.atom)
        };
        let Some(atom) = self.ctx().scopes.iter().rev().find_map(named) else {
            return false;
        };
        !self.others_see(atom) && !expr_references_any(self.arena, value, &[atom], self.atom_eval)
    }
}

/// Whether the last step of computing `expr` is a call, or can be one.
fn gives_call(arena: &AstArena, mut expr: ExprId) -> bool {
    while !expr.is_none() {
        expr = unwrap_paren(arena, expr);
        expr = match arena.expr(expr).kind {
            ExprKind::Call { callee, .. } => {
                return !matches!(arena.expr(callee).kind, ExprKind::Super);
            }
            ExprKind::New { .. } => return true,
            ExprKind::Member { object, .. } => object,
            ExprKind::Logical { right, .. } => right,
            ExprKind::Conditional {
                consequent,
                alternate,
                ..
            } => match arena.expr(unwrap_paren(arena, consequent)).kind {
                ExprKind::Call { .. } | ExprKind::New { .. } => return true,
                _ => alternate,
            },
            _ => return false,
        };
    }
    false
}

struct FirstUse(Vec<Candidate>);

impl FirstUse {
    fn declares(&mut self, arena: &AstArena, pat: PatId) {
        let start = arena.pat(pat).span.start;
        let mut names = NameList::new();
        pattern_names(arena, pat, &mut names);
        for one in &mut self.0 {
            if names.iter().any(|&(atom, _)| atom == one.atom) {
                one.declared = one.declared.min(start);
            }
        }
    }
}

impl Visit for FirstUse {
    fn identifier(&mut self, atom: Atom, start: u32) {
        for one in self.0.iter_mut().filter(|one| one.atom == atom) {
            one.used = one.used.min(start);
        }
    }

    fn declarator(&mut self, arena: &AstArena, _: VarKind, decl: &VarDeclarator) {
        self.declares(arena, decl.pat);
    }

    fn loop_head(&mut self, arena: &AstArena, head: &ForHead) {
        if let ForHead::Var(_, decls) = head {
            for decl in arena.declarators(*decls) {
                self.declares(arena, decl.pat);
            }
        }
    }
}
