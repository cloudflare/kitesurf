// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Capture and restore compiler ancestor state for lazy function compilation.

#![forbid(unsafe_code)]

use std::borrow::Cow;

use smallvec::SmallVec;

use crate::atom::Atom;
use crate::compiler::emit::{Compiler, FuncCtx};
use crate::compiler::lazy::{LazyCompilerSnapshot, LazyParentSnapshot};
use crate::compiler::scope::{BindingKind, ScopeFrame, ScopeSnapshot};

const MAX_SHARED_SNAPSHOT_BINDINGS: usize = 128;

fn retains_binding(binding: &crate::compiler::scope::Binding) -> bool {
    !binding.global
        || matches!(
            binding.kind,
            BindingKind::Let | BindingKind::Const | BindingKind::Class
        )
}

impl<'a> Compiler<'a> {
    /// Saves what a function that mentions only `refs` can see of the functions around it. A copy
    /// of all their names for each function would grow with the square of the script.
    #[optimize(size)]
    pub(crate) fn capture_lazy_snapshot(
        &mut self,
        parent: usize,
        refs: &[Atom],
    ) -> LazyCompilerSnapshot {
        let mut indices: SmallVec<[usize; 8]> = SmallVec::new();
        let mut cursor = Some(parent);
        while let Some(index) = cursor {
            indices.push(index);
            cursor = self.funcs.get(index).and_then(|ctx| ctx.parent);
        }
        for &index in &indices {
            self.scan_owner_consts(index);
        }
        let mut parents = Vec::with_capacity(indices.len());
        for (new_index, &index) in indices.iter().rev().enumerate() {
            let Some(ctx) = self.funcs.get(index) else {
                continue;
            };
            let mut scopes = Vec::with_capacity(ctx.scopes.len());
            for frame in &ctx.scopes {
                let mut snapshot = frame.snapshot_retained(refs, retains_binding);
                for binding in &mut snapshot.bindings {
                    binding.owner = new_index;
                }
                scopes.push(snapshot);
            }
            let const_regs = if ctx.const_regs.is_empty() {
                Default::default()
            } else {
                scopes
                    .iter()
                    .flat_map(|scope| &scope.bindings)
                    .filter_map(|binding| Some((binding.reg, *ctx.const_regs.get(&binding.reg)?)))
                    .collect()
            };
            parents.push(LazyParentSnapshot {
                strict: ctx.strict,
                class_init: ctx.class_init,
                super_call: ctx.super_call,
                scopes,
                dynamic_scopes: ctx.dynamic_scopes.to_vec(),
                eval: ctx.eval.clone(),
                const_regs,
                const_scan_done: ctx.const_scan_done,
                func_scope: ctx.func_scope,
                checks_uninitialized_this: ctx.checks_uninitialized_this,
                this_initialized: ctx.this_initialized,
                prove_this_initialized: ctx.prove_this_initialized,
            });
        }
        let const_atoms = if self.const_atoms.is_empty() {
            Default::default()
        } else {
            refs.iter()
                .copied()
                .filter(|atom| self.const_atoms.contains(atom))
                .collect()
        };
        LazyCompilerSnapshot {
            parents,
            private_scopes: self.private_scopes.clone(),
            const_atoms,
            next_binding_id: self.next_binding_id,
        }
    }

    fn capture_lazy_snapshot_all(&mut self, parent: usize) -> LazyCompilerSnapshot {
        let mut indices: SmallVec<[usize; 8]> = SmallVec::new();
        let mut cursor = Some(parent);
        while let Some(index) = cursor {
            indices.push(index);
            cursor = self.funcs.get(index).and_then(|ctx| ctx.parent);
        }
        for &index in &indices {
            self.scan_owner_consts(index);
        }
        let mut parents = Vec::with_capacity(indices.len());
        for (new_index, &index) in indices.iter().rev().enumerate() {
            let Some(ctx) = self.funcs.get(index) else {
                continue;
            };
            let mut scopes = Vec::with_capacity(ctx.scopes.len());
            for frame in &ctx.scopes {
                let mut snapshot = ScopeSnapshot {
                    bindings: frame
                        .bindings
                        .iter()
                        .copied()
                        .filter(retains_binding)
                        .collect(),
                    start_reg: frame.start_reg,
                    wide_start: frame.wide_start,
                    simple_catch: frame.simple_catch,
                    own_vars: frame.own_vars,
                };
                for binding in &mut snapshot.bindings {
                    binding.owner = new_index;
                }
                scopes.push(snapshot);
            }
            let const_regs = if ctx.const_regs.is_empty() {
                Default::default()
            } else {
                scopes
                    .iter()
                    .flat_map(|scope| &scope.bindings)
                    .filter_map(|binding| Some((binding.reg, *ctx.const_regs.get(&binding.reg)?)))
                    .collect()
            };
            parents.push(LazyParentSnapshot {
                strict: ctx.strict,
                class_init: ctx.class_init,
                super_call: ctx.super_call,
                scopes,
                dynamic_scopes: ctx.dynamic_scopes.to_vec(),
                eval: ctx.eval.clone(),
                const_regs,
                const_scan_done: ctx.const_scan_done,
                func_scope: ctx.func_scope,
                checks_uninitialized_this: ctx.checks_uninitialized_this,
                this_initialized: ctx.this_initialized,
                prove_this_initialized: ctx.prove_this_initialized,
            });
        }
        let mut snapshot = LazyCompilerSnapshot {
            parents,
            private_scopes: self.private_scopes.clone(),
            const_atoms: self.const_atoms.clone(),
            next_binding_id: self.next_binding_id,
        };
        snapshot.shift(self.lazy_origin);
        snapshot
    }

    pub(crate) fn lazy_stub_refs(
        &self,
        free_refs: crate::parser::ast::Range,
        parent: usize,
        is_arrow: bool,
        no_refs: bool,
    ) -> Cow<'a, [Atom]> {
        if !no_refs {
            return Cow::Borrowed(self.arena.names(free_refs));
        }
        let mut out = Vec::new();
        let mut cursor = Some(parent);
        while let Some(index) = cursor {
            let ctx = &self.funcs[index];
            for frame in &ctx.scopes {
                for binding in &frame.bindings {
                    let keep =
                        retains_binding(binding) && (is_arrow || binding.atom != self.atom_this);
                    if keep && !out.contains(&binding.atom) {
                        out.push(binding.atom);
                    }
                }
            }
            cursor = ctx.parent;
        }
        Cow::Owned(out)
    }

    fn can_omit_snapshot(&self, parent: usize, refs: &[Atom], is_arrow: bool) -> bool {
        if !self.private_scopes.is_empty()
            || refs.iter().any(|atom| self.const_atoms.contains(atom))
        {
            return false;
        }
        let mut cursor = Some(parent);
        while let Some(index) = cursor {
            let ctx = &self.funcs[index];
            if !ctx.dynamic_scopes.is_empty() {
                return false;
            }
            if is_arrow
                && (ctx.class_init
                    || ctx.super_call
                    || ctx.checks_uninitialized_this
                    || ctx.this_initialized)
            {
                return false;
            }
            for frame in &ctx.scopes {
                for &atom in refs {
                    if frame.find(atom).is_some_and(|b| retains_binding(&b)) {
                        return false;
                    }
                }
            }
            cursor = ctx.parent;
        }
        true
    }

    pub(crate) fn lazy_stub_snapshot(
        &mut self,
        parent: usize,
        refs: &[Atom],
        is_arrow: bool,
        no_refs: bool,
        no_captures: bool,
    ) -> Option<std::sync::Arc<LazyCompilerSnapshot>> {
        if no_captures && self.can_omit_snapshot(parent, refs, is_arrow) {
            return None;
        }
        if let Some((p, epoch, origin, cached)) = &self.sibling_snapshot
            && (*p, *epoch, *origin) == (parent, self.snapshot_epoch, self.lazy_origin)
        {
            return Some(std::sync::Arc::clone(cached));
        }
        let mut total_retained = 0usize;
        let mut cursor = Some(parent);
        while let Some(index) = cursor {
            let Some(ctx) = self.funcs.get(index) else {
                break;
            };
            for frame in &ctx.scopes {
                total_retained += frame
                    .bindings
                    .iter()
                    .filter(|&binding| retains_binding(binding))
                    .count();
            }
            cursor = ctx.parent;
        }
        if total_retained <= MAX_SHARED_SNAPSHOT_BINDINGS
            && self.const_atoms.len() <= MAX_SHARED_SNAPSHOT_BINDINGS
        {
            let snapshot = std::sync::Arc::new(self.capture_lazy_snapshot_all(parent));
            self.sibling_snapshot = Some((
                parent,
                self.snapshot_epoch,
                self.lazy_origin,
                std::sync::Arc::clone(&snapshot),
            ));
            return Some(snapshot);
        }
        let shareable = no_refs
            && no_captures
            && self.lazy_origin == 0
            && self.private_scopes.is_empty()
            && self.funcs[parent].scopes.len() == 1
            && self.funcs[parent].dynamic_scopes.is_empty();
        if shareable {
            let key = (
                parent,
                self.funcs[parent].scopes[0].bindings.len(),
                self.const_atoms.len(),
            );
            if let Some((p, b, c, cached)) = &self.top_level_snapshot
                && (*p, *b, *c) == key
            {
                return Some(std::sync::Arc::clone(cached));
            }
            let snapshot = std::sync::Arc::new(self.capture_lazy_snapshot(parent, refs));
            self.top_level_snapshot = Some((key.0, key.1, key.2, std::sync::Arc::clone(&snapshot)));
            return Some(snapshot);
        }
        let mut snapshot = self.capture_lazy_snapshot(parent, refs);
        snapshot.shift(self.lazy_origin);
        Some(std::sync::Arc::new(snapshot))
    }

    pub(crate) fn restore_lazy_snapshot(&mut self, snapshot: &LazyCompilerSnapshot, origin: i64) {
        self.funcs.clear();
        self.private_scopes = snapshot.private_scopes.clone();
        self.const_atoms = snapshot.const_atoms.clone();
        self.next_binding_id = snapshot.next_binding_id.max(1);
        let rebase = |pos: u32| -> u32 {
            let relative = i64::from(pos) - origin;
            if relative <= 0 {
                0
            } else {
                relative.min(i64::from(u32::MAX)) as u32
            }
        };
        for (index, parent) in snapshot.parents.iter().enumerate() {
            let mut ctx = FuncCtx::new(index.checked_sub(1), parent.strict, false, Atom::INVALID);
            ctx.class_init = parent.class_init;
            ctx.super_call = parent.super_call;
            ctx.checks_uninitialized_this = parent.checks_uninitialized_this;
            ctx.this_initialized = parent.this_initialized;
            ctx.prove_this_initialized = parent.prove_this_initialized;
            ctx.scopes = parent
                .scopes
                .iter()
                .cloned()
                .map(|mut frame| {
                    for binding in &mut frame.bindings {
                        binding.init_pos = rebase(binding.init_pos);
                    }
                    ScopeFrame::from_snapshot(frame)
                })
                .collect();
            ctx.dynamic_scopes = parent.dynamic_scopes.iter().copied().collect();
            ctx.eval = parent.eval.clone();
            ctx.const_regs = parent.const_regs.clone();
            ctx.const_scan_done = parent.const_scan_done;
            ctx.func_scope = parent.func_scope;
            if index > 0 {
                let prev = &self.funcs[index - 1];
                ctx.ancestor_has_dynamic =
                    prev.ancestor_has_dynamic || !prev.dynamic_scopes.is_empty();
            }
            self.funcs.push(ctx);
        }
        self.cur = self.funcs.len().saturating_sub(1);
        self.bump_snapshot_epoch();
    }
}
