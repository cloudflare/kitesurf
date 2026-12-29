// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Parser-side lazy metadata: free references and function flags.

use crate::small_map::SmallSet;

use crate::compiler::scope::{NameList, collect_block_lexicals, collect_function_vars, pattern_names};
use crate::parser::ast::{
    AstArena, ExprId, ExprKind, ForHead, ForInit, LazyBits, MemberProp, PatId, Program, Range,
    StmtId, StmtKind, SwitchCase, VarKind,
};

struct LazyScope {
    user: u32,
    start: usize,
    declared_start: usize,
    var_start: usize,
    is_fn_body: bool,
    has_block_fn: bool,
}

/// The names that the current function refers to outside its own scopes. Each scope keeps the
/// names it declares and the names it could refer to freely; the atom table remembers which scope
/// used a name last, so the reference log holds each name once per scope.
pub(crate) struct LazyRefs {
    declared_pool: Vec<Atom>,
    var_pool: Vec<Atom>,
    scopes: Vec<LazyScope>,
}

        atoms.reserve(source.len() / 4096);
            top_level_code: true,
            has_top_level_await: false,
            labels: Vec::new(),
            label_names: SmallVec::new(),
            failed_arrows: SmallSet::default(),
            arrow_cache: super::expr::ArrowCache::default(),
    fn lazy_state_mut(&mut self) -> Option<&mut LazyRefs> {
        if self.lazy_depth == 0 {
            return None;
        }
        let state = self.lazy_refs.as_deref_mut()?;
        if state.scopes.is_empty() {
            return None;
        }
        Some(state)
    }

    pub(crate) fn enter_lazy_scope(&mut self) {
        self.lazy_depth = self.lazy_depth.saturating_add(1);
                declared_pool: Vec::new(),
                var_pool: Vec::new(),
                scopes: Vec::new(),
        let user = atoms.new_user();
        state.scopes.push(LazyScope {
            user,
            is_fn_body: false,
            has_block_fn: false,
        });
    }

    /// Pushes a scope inside a function. Top-level code records no references, so it skips this.
    pub(crate) fn push_lazy_scope(&mut self) -> u32 {
        let saved_depth = self.lazy_depth;
            return saved_depth;
        }
        let atoms = &mut *self.atoms;
        let Some(state) = self.lazy_refs.as_deref_mut() else {
            return saved_depth;
        };
        self.lazy_depth = saved_depth.saturating_add(1);
        let user = atoms.new_user();
        state.scopes.push(LazyScope {
            user,
            has_block_fn: false,
        });
        saved_depth
    }

    pub(crate) fn declare_lazy_name(&mut self, atom: Atom) {
        if self.skip_lazy_blocks {
        let Some(state) = self.lazy_state_mut() else {
        let Some(state) = self.lazy_state_mut() else {
            return;
        };
        state.declared_pool.push(atom);
    }

    /// Records a `var` name in the innermost enclosing function body scope.
    pub(crate) fn declare_lazy_var(&mut self, atom: Atom) {
        let Some(state) = self.lazy_state_mut() else {
            return;
        };
        if !state.scopes.iter().any(|scope| scope.is_fn_body) {
            return;
        }
        state.var_pool.push(atom);
    }

    pub(crate) fn declare_lazy_specials(&mut self, include_arguments: bool) {
        let Some(state) = self.lazy_state_mut() else {
            return;
        };
        let own = state.own_names;
        state.declared_pool.push(own[0]);
        state.declared_pool.push(own[2]);
        if include_arguments {
            state.declared_pool.push(own[1]);
        }
    }

    /// Marks a nested function declaration for Annex B hoisting, or declares a body-level one.
    pub(crate) fn note_lazy_function_decl(&mut self, name: Option<Atom>) {
        if self.skip_lazy_blocks {
        let Some(state) = self.lazy_state_mut() else {
            return;
        };
        let Some(body_idx) = state.scopes.iter().rposition(|scope| scope.is_fn_body) else {
            return;
        };
        if body_idx + 1 == state.scopes.len() {
            if let Some(atom) = name {
                state.declared_pool.push(atom);
            }
        } else {
            state.scopes[body_idx].has_block_fn = true;
        }
    }

    pub(crate) fn declare_lazy_block_lexicals(&mut self, stmts: &[StmtId]) {
        }
    }

    fn lazy_pattern_names(&self, pat: PatId) -> NameList {
        let mut names = NameList::new();
        pattern_names(&self.arena, pat, &mut names);
        names
    }

    pub(crate) fn declare_lazy_pattern_names(&mut self, pat: PatId) {
        let names = self.lazy_pattern_names(pat);
        for (atom, _) in names {
            self.declare_lazy_name(atom);
        }
    }

    pub(crate) fn declare_lazy_pattern_var(&mut self, pat: PatId) {
        let names = self.lazy_pattern_names(pat);
        for (atom, _) in names {
            self.declare_lazy_var(atom);
        }
    }

    pub(crate) fn declare_lazy_switch_lexicals(&mut self, cases: &[SwitchCase]) {
        let atoms = {
            let mut atoms: SmallVec<[Atom; 8]> = SmallVec::new();
            for case in cases {
                let stmts = self.arena.stmt_items(case.consequent);
                for decl in collect_block_lexicals(&self.arena, stmts) {
                    atoms.push(decl.atom);
                }
            }
            atoms
        };
        for atom in atoms {
            self.declare_lazy_name(atom);
        }
    }

    pub(crate) fn declare_lazy_for_lexicals(&mut self, stmt: StmtId) {
        let decls = {
            let arena = &self.arena;
            match &arena.stmt(stmt).kind {
                StmtKind::For {
                    init: ForInit::Var(kind, decls),
                    ..
                } if *kind != VarKind::Var => Some(*decls),
                StmtKind::ForIn {
                    left: ForHead::Var(kind, decls),
                    ..
                }
                | StmtKind::ForOf {
                    left: ForHead::Var(kind, decls),
                    ..
                } if *kind != VarKind::Var => Some(*decls),
                _ => None,
            }
        };
        let Some(decls) = decls else {
            return;
        };
        let names = {
            let mut names = NameList::new();
            for decl in self.arena.declarators(decls) {
                pattern_names(&self.arena, decl.pat, &mut names);
            }
            names
        };
        for (atom, _) in names {
            self.declare_lazy_name(atom);
        }
    }

    pub(crate) fn pop_lazy_scope(&mut self, saved_depth: u32) {
        }
    }

    pub(crate) fn finish_lazy_function_scope(
        &mut self,
        saved_depth: u32,
        body: Range,
        sloppy: bool,
        own_name: Option<Atom>,
        is_arrow: bool,
        let has_block_fn = self
            .lazy_refs
            .as_ref()
            .and_then(|state| state.scopes.last())
            .is_some_and(|scope| scope.has_block_fn);
        {
            if sloppy && has_block_fn {
                }
            }
            }
        }
        self.lazy_depth = saved_depth;
        names
    }

        let Some(state) = self.lazy_refs.as_deref_mut() else {
        };
        let Some(frame) = state.scopes.pop() else {
            }
        };
        let Some(state) = self.lazy_state_mut() else {
    }

    pub(crate) fn note_lazy_ref(&mut self, atom: Atom) {
            return;
        }
        let Some(state) = self.lazy_refs.as_deref_mut() else {
            return;
        };
        }
    }

    pub(crate) fn lazy_flags(&self) -> u8 {
        u8::from(self.has_dynamic)
            | (u8::from(self.has_with) << 1)
            | (u8::from(self.has_private) << 2)
    }

            (
                state.refs.len() as u32,
                state.declared_pool.len() as u32,
                state.var_pool.len() as u32,
            )
        })
    }

    pub(crate) fn restore_lazy_checkpoint(
        &mut self,
        depth: u32,
        refs_len: usize,
        declared_len: usize,
        vars_len: usize,
    ) {
        if let Some(state) = self.lazy_refs.as_deref_mut() {
            }
            state.declared_pool.truncate(declared_len);
            state.var_pool.truncate(vars_len);
        }
        self.lazy_depth = depth;
    }

        }
            ExprKind::Function(func) | ExprKind::Arrow(func) => func,
            _ => return false,
        };
        self.arena.functions[func.0 as usize]
            .lazy
            .set(LazyBits::IMMEDIATE);
        true
    }

    pub(crate) fn clear_immediate_function(&mut self, mut expr: ExprId) {
        let func = loop {
            match self.arena.expr(expr).kind {
                ExprKind::Paren { inner } => expr = inner,
                ExprKind::Sequence { items } => {
                    let Some(&last) = self.arena.expr_items(items).last() else {
                        return;
                    };
                    expr = last;
                }
                ExprKind::Function(func) | ExprKind::Arrow(func) => break func,
                _ => return,
            }
        };
        let lazy = &mut self.arena.functions[func.0 as usize].lazy;
        lazy.0 &= !LazyBits::IMMEDIATE;
    }

        let mut bind_args: Vec<Range> = Vec::new();
    pub(crate) fn function_lazy_bits(&self, allowed: bool) -> LazyBits {
        let mut bits = LazyBits::default();
        if allowed {
            bits.set(LazyBits::ALLOWED);
        }
        if self.ctx.allow_super {
            bits.set(LazyBits::ALLOW_SUPER);
        }
        if self.ctx.allow_super_call {
            bits.set(LazyBits::ALLOW_SUPER_CALL);
        }
        if self.ctx.class_init {
            bits.set(LazyBits::CLASS_INIT);
        }
        if self.ctx.await_reserved {
            bits.set(LazyBits::AWAIT_RESERVED);
        }
        if self.ctx.yield_reserved {
            bits.set(LazyBits::YIELD_RESERVED);
        }
        if self.ctx.in_function {
            bits.set(LazyBits::IN_FUNCTION);
        }
        if self.is_module {
            bits.set(LazyBits::IS_MODULE);
        }
        if self.has_with || self.has_direct_eval || self.has_private || self.has_dynamic {
            bits.set(LazyBits::DYNAMIC);
        }
        bits
    }
}
