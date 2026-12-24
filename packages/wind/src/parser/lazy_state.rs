// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Parser-side lazy metadata: free references and function flags.

use rustc_hash::FxHashSet;
use smallvec::SmallVec;

use crate::atom::Atom;
use crate::compiler::scope::{NameList, collect_block_lexicals, collect_function_vars, pattern_names};
use crate::parser::Parser;
use crate::parser::ast::{
    ExprId, ExprKind, ForHead, ForInit, LazyBits, MemberProp, PatId, Range, StmtId, StmtKind,
    SwitchCase, VarKind,
};

/// One open scope of the free-reference stack. `start`, `declared_start`, `var_start` and
/// `order_start` are offsets into the pools on `LazyRefs`.
struct LazyScope {
    user: u32,
    start: usize,
    declared_start: usize,
    var_start: usize,
    order_start: usize,
    is_function: bool,
    is_fn_body: bool,
    has_block_fn: bool,
}

/// The names that the current function refers to outside its own scopes. Each scope keeps the
/// names it declares and the names it could refer to freely; the atom table remembers which scope
/// used a name last, so the reference log holds each name once per scope.
pub(crate) struct LazyRefs {
    refs: Vec<(Atom, u32)>,
    declared_pool: Vec<Atom>,
    var_pool: Vec<Atom>,
    order_pool: Vec<Atom>,
    scopes: Vec<LazyScope>,
    own_names: [Atom; 3],
}

impl Parser<'_> {
    pub(crate) fn enter_lazy_scope(&mut self) {
        self.lazy_depth = self.lazy_depth.saturating_add(1);
        let atoms = &mut *self.atoms;
        let state = self.lazy_refs.get_or_insert_with(|| {
            Box::new(LazyRefs {
                refs: Vec::new(),
                declared_pool: Vec::new(),
                var_pool: Vec::new(),
                order_pool: Vec::new(),
                scopes: Vec::new(),
                own_names: ["this", "arguments", "new.target"].map(|name| atoms.intern(name)),
            })
        });
        let user = atoms.new_user();
        let start = state.refs.len();
        let declared_start = state.declared_pool.len();
        let var_start = state.var_pool.len();
        let order_start = state.order_pool.len();
        state.scopes.push(LazyScope {
            user,
            start,
            declared_start,
            var_start,
            order_start,
            is_function: true,
            is_fn_body: false,
            has_block_fn: false,
        });
    }

    /// Pushes a scope inside a function. Top-level code records no references, so it skips this.
    pub(crate) fn push_lazy_scope(&mut self) -> u32 {
        let saved_depth = self.lazy_depth;
        if saved_depth == 0 {
            return saved_depth;
        }
        let atoms = &mut *self.atoms;
        let Some(state) = self.lazy_refs.as_deref_mut() else {
            return saved_depth;
        };
        self.lazy_depth = saved_depth.saturating_add(1);
        let user = atoms.new_user();
        let start = state.refs.len();
        let declared_start = state.declared_pool.len();
        let var_start = state.var_pool.len();
        let order_start = state.order_pool.len();
        let is_fn_body = state.scopes.last().is_some_and(|scope| scope.is_function);
        state.scopes.push(LazyScope {
            user,
            start,
            declared_start,
            var_start,
            order_start,
            is_function: false,
            is_fn_body,
            has_block_fn: false,
        });
        saved_depth
    }

    pub(crate) fn declare_lazy_name(&mut self, atom: Atom) {
        let Some(state) = self.lazy_refs.as_deref_mut() else {
            return;
        };
        if state.scopes.is_empty() {
            return;
        }
        state.declared_pool.push(atom);
    }

    /// Records a `var` name in the innermost enclosing function body scope.
    pub(crate) fn declare_lazy_var(&mut self, atom: Atom) {
        let Some(state) = self.lazy_refs.as_deref_mut() else {
            return;
        };
        if !state.scopes.iter().any(|scope| scope.is_fn_body) {
            return;
        }
        state.var_pool.push(atom);
    }

    pub(crate) fn declare_lazy_specials(&mut self, include_arguments: bool) {
        let Some(state) = self.lazy_refs.as_deref_mut() else {
            return;
        };
        let own = state.own_names;
        if state.scopes.is_empty() {
            return;
        }
        state.declared_pool.push(own[0]);
        state.declared_pool.push(own[2]);
        if include_arguments {
            state.declared_pool.push(own[1]);
        }
    }

    /// Marks a nested function declaration for Annex B hoisting, or declares a body-level one.
    pub(crate) fn note_lazy_function_decl(&mut self, name: Option<Atom>) {
        let Some(state) = self.lazy_refs.as_deref_mut() else {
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
        let decls = collect_block_lexicals(&self.arena, stmts);
        for decl in decls {
            self.declare_lazy_name(decl.atom);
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
        if self.lazy_depth > saved_depth {
            let _ = self.pop_lazy_frame(false, None);
        }
    }

    pub(crate) fn finish_lazy_function_scope(
        &mut self,
        saved_depth: u32,
        body: Range,
        sloppy: bool,
        own_name: Option<Atom>,
        is_arrow: bool,
    ) -> Range {
        let has_block_fn = self
            .lazy_refs
            .as_ref()
            .and_then(|state| state.scopes.last())
            .is_some_and(|scope| scope.has_block_fn);
        let mut body_names: SmallVec<[Atom; 8]> = self.take_lazy_body_vars();
        {
            let stmts = self.arena.stmt_items(body);
            if sloppy && has_block_fn {
                for (atom, _) in collect_function_vars(&self.arena, stmts, true) {
                    body_names.push(atom);
                }
            }
            for decl in collect_block_lexicals(&self.arena, stmts) {
                body_names.push(decl.atom);
            }
        }
        for atom in body_names {
            self.declare_lazy_name(atom);
        }
        let _ = self.pop_lazy_frame(false, None);
        let atoms = self.pop_lazy_frame(!is_arrow, own_name);
        let names = self.arena.append_names(atoms);
        self.lazy_depth = saved_depth;
        names
    }

    fn take_lazy_body_vars(&mut self) -> SmallVec<[Atom; 8]> {
        let Some(state) = self.lazy_refs.as_deref_mut() else {
            return SmallVec::new();
        };
        let Some(scope) = state.scopes.last() else {
            return SmallVec::new();
        };
        if !scope.is_fn_body {
            return SmallVec::new();
        }
        let start = scope.var_start;
        state.var_pool[start..].iter().copied().collect()
    }

    fn pop_lazy_frame(
        &mut self,
        skip_specials: bool,
        own_name: Option<Atom>,
    ) -> SmallVec<[Atom; 8]> {
        let Some(state) = self.lazy_refs.as_deref_mut() else {
            return SmallVec::new();
        };
        let Some(frame) = state.scopes.pop() else {
            return SmallVec::new();
        };
        self.lazy_depth = self.lazy_depth.saturating_sub(1);
        let start = frame.start;
        let declared_start = frame.declared_start;
        let order_start = frame.order_start;
        let entries = {
            let declared = &state.declared_pool[declared_start..];
            let order = &state.order_pool[order_start..];
            let declared_set: Option<FxHashSet<Atom>> =
                (declared.len() > 16).then(|| declared.iter().copied().collect());
            let order_set: Option<FxHashSet<Atom>> =
                (order.len() > 16).then(|| order.iter().copied().collect());
            let mut entries: SmallVec<[(Atom, bool); 8]> = SmallVec::new();
            for &(atom, before) in &state.refs[start..] {
                self.atoms.set_last_user(atom, before);
                let declared_hit = match &declared_set {
                    Some(set) => set.contains(&atom),
                    None => declared.contains(&atom),
                };
                let order_hit = match &order_set {
                    Some(set) => set.contains(&atom),
                    None => order.contains(&atom),
                };
                entries.push((atom, !order_hit && !declared_hit));
            }
            entries
        };
        state.refs.truncate(start);
        state.declared_pool.truncate(declared_start);
        state.order_pool.truncate(order_start);
        if frame.is_fn_body {
            state.var_pool.truncate(frame.var_start);
        }
        let own_names = state.own_names;
        let parent_user = state.scopes.last().map(|scope| scope.user);
        if let Some(parent_user) = parent_user {
            let parent_order_start = state.scopes.last().map_or(0, |scope| scope.order_start);
            for &(atom, free) in &entries {
                if skip_specials && own_names.contains(&atom) {
                    continue;
                }
                let before = self.atoms.set_last_user(atom, parent_user);
                let mark_free = free && Some(atom) != own_name;
                if before != parent_user {
                    state.refs.push((atom, before));
                    if !mark_free {
                        state.order_pool.push(atom);
                    }
                } else if mark_free
                    && parent_order_start < state.order_pool.len()
                    && let Some(pos) = state.order_pool[parent_order_start..]
                        .iter()
                        .position(|&a| a == atom)
                {
                    state.order_pool.swap_remove(parent_order_start + pos);
                }
            }
        }
        let mut free_atoms: SmallVec<[Atom; 8]> = SmallVec::new();
        for &(atom, free) in &entries {
            if free {
                free_atoms.push(atom);
            }
        }
        free_atoms
    }

    #[inline]
    pub(crate) fn note_lazy_ref(&mut self, atom: Atom) {
        if atom.is_invalid() {
            return;
        }
        let Some(state) = self.lazy_refs.as_deref_mut() else {
            return;
        };
        let Some(user) = state.scopes.last().map(|scope| scope.user) else {
            return;
        };
        let before = self.atoms.set_last_user(atom, user);
        if before != user {
            state.refs.push((atom, before));
            return;
        }
        if let Some(start) = state.scopes.last().map(|scope| scope.order_start)
            && start < state.order_pool.len()
            && let Some(pos) = state.order_pool[start..].iter().position(|&a| a == atom)
        {
            state.order_pool.swap_remove(start + pos);
        }
    }

    pub(crate) fn lazy_flags(&self) -> u8 {
        u8::from(self.has_dynamic)
            | (u8::from(self.has_with) << 1)
            | (u8::from(self.has_private) << 2)
            | (u8::from(self.mentions_super) << 3)
    }

    pub(crate) fn restore_scope_flags(&mut self, saved: u8, inner_is_arrow: bool) {
        let inner_dynamic =
            self.has_dynamic || self.has_direct_eval || self.has_with || self.has_private;
        let inner_super = self.mentions_super || self.has_direct_eval;
        self.has_dynamic = (saved & 1 != 0) || inner_dynamic;
        self.has_with = (saved & 2 != 0) || self.has_with;
        self.has_private = (saved & 4 != 0) || self.has_private;
        self.mentions_super = (saved & 8 != 0) || (inner_is_arrow && inner_super);
    }

    pub(crate) fn restore_checkpoint_flags(&mut self, saved: u8) {
        self.has_dynamic = saved & 1 != 0;
        self.has_with = saved & 2 != 0;
        self.has_private = saved & 4 != 0;
        self.mentions_super = saved & 8 != 0;
    }

    pub(crate) fn lazy_lens(&self) -> (u32, u32, u32, u32) {
        self.lazy_refs.as_ref().map_or((0, 0, 0, 0), |state| {
            (
                state.refs.len() as u32,
                state.declared_pool.len() as u32,
                state.var_pool.len() as u32,
                state.order_pool.len() as u32,
            )
        })
    }

    pub(crate) fn restore_lazy_checkpoint(
        &mut self,
        depth: u32,
        refs_len: usize,
        declared_len: usize,
        vars_len: usize,
        order_len: usize,
    ) {
        if let Some(state) = self.lazy_refs.as_deref_mut() {
            for (atom, before) in state.refs.drain(refs_len..).rev() {
                self.atoms.set_last_user(atom, before);
            }
            state.declared_pool.truncate(declared_len);
            state.var_pool.truncate(vars_len);
            state.order_pool.truncate(order_len);
            state.scopes.truncate(depth as usize);
        }
        self.lazy_depth = depth;
    }

    pub(crate) fn mark_immediate_function(&mut self, mut expr: ExprId) -> bool {
        while let ExprKind::Paren { inner } = self.arena.expr(expr).kind {
            expr = inner;
        }
        let func = match self.arena.expr(expr).kind {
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

    pub(crate) fn mark_immediate_args(&mut self, args: Range) {
        for offset in 0..args.len {
            let arg = self.arena.expr_items(args)[offset as usize];
            self.mark_immediate_function(arg);
        }
    }

    fn bind_target(&self, mut callee: ExprId) -> Option<ExprId> {
        loop {
            match self.arena.expr(callee).kind {
                ExprKind::Paren { inner } => callee = inner,
                ExprKind::Sequence { items } => {
                    callee = *self.arena.expr_items(items).last()?;
                }
                ExprKind::Member {
                    object,
                    property: MemberProp::Ident(atom),
                    ..
                } if self.atom_is(atom, "bind") => return Some(object),
                _ => return None,
            }
        }
    }

    pub(crate) fn mark_immediate_callee(&mut self, mut callee: ExprId) -> bool {
        let mut bind_args: SmallVec<[Range; 2]> = SmallVec::new();
        loop {
            match self.arena.expr(callee).kind {
                ExprKind::Paren { inner } => callee = inner,
                ExprKind::Sequence { items } => {
                    let Some(&last) = self.arena.expr_items(items).last() else {
                        return false;
                    };
                    callee = last;
                }
                ExprKind::Member {
                    object,
                    property: MemberProp::Ident(atom),
                    ..
                } if matches!(self.atom_text(atom), "call" | "apply") => {
                    callee = object;
                }
                ExprKind::Call {
                    callee: inner,
                    args,
                    ..
                } => {
                    let Some(object) = self.bind_target(inner) else {
                        return false;
                    };
                    bind_args.push(args);
                    callee = object;
                }
                ExprKind::Function(func) | ExprKind::Arrow(func) => {
                    self.arena.functions[func.0 as usize]
                        .lazy
                        .set(LazyBits::IMMEDIATE);
                    for args in bind_args {
                        self.mark_immediate_args(args);
                    }
                    return true;
                }
                _ => return false,
            }
        }
    }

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
