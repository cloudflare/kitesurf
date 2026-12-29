// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Capture and restore compiler ancestor state for lazy function compilation.

#![forbid(unsafe_code)]

use alloc::borrow::Cow;
use alloc::sync::Arc;
use alloc::boxed::Box;
use alloc::vec::Vec;

use smallvec::SmallVec;

use crate::atom::Atom;
use crate::compiler::emit::{Compiler, FuncCtx, FuncSnapshotCache, const_reg, set_const_reg};
use crate::compiler::lazy::{LazyCompilerSnapshot, LazyParentSnapshot};
use crate::compiler::scope::{BindingKind, ScopeFrame, ScopeSnapshot, retains_binding};

impl<'a> Compiler<'a> {
    fn build_parent_snapshot_from_scopes(
        &self,
        index: usize,
        scopes: Vec<Arc<ScopeSnapshot>>,
        origin_shift: i64,
    ) -> LazyParentSnapshot {
        let ctx = &self.funcs[index];
        let mut const_regs: Vec<(u8, crate::value::Value)> = Vec::new();
        let mut const_atoms: SmallVec<[Atom; 8]> = SmallVec::new();
        if !ctx.const_regs.is_empty() {
            for scope in &scopes {
                for binding in scope.bindings.iter() {
                    let Some(value) = const_reg(&ctx.const_regs, binding.reg) else {
                        continue;
                    };
                    set_const_reg(&mut const_regs, binding.reg, value);
                    if matches!(binding.kind, BindingKind::Const | BindingKind::FunctionName) {
                        const_atoms.push(binding.atom);
                    }
                }
            }
        }
        LazyParentSnapshot {
            strict: ctx.strict,
            class_init: ctx.class_init,
            super_call: ctx.super_call,
            scopes,
            dynamic_scopes: ctx.dynamic_scopes.to_vec(),
            eval: ctx.eval.clone(),
            const_regs,
            const_atoms,
            const_scan_done: ctx.const_scan_done,
            func_scope: ctx.func_scope,
            checks_uninitialized_this: ctx.checks_uninitialized_this,
            this_initialized: ctx.this_initialized,
            prove_this_initialized: ctx.prove_this_initialized,
            origin_shift,
        }
    }

    #[inline(never)]
    #[optimize(size)]
    fn capture_parent_snapshot(
        &mut self,
        index: usize,
        origin_shift: i64,
    ) -> Arc<LazyParentSnapshot> {
        if let Some(cached) = self
            .snapshot_cache
            .get(index)
            .and_then(|slot| slot.parent.as_ref())
        {
            let cached = Arc::clone(cached);
            #[cfg(test)]
            self.assert_parent_cache_hit(index, origin_shift, &cached);
            return cached;
        }
        let scopes: Vec<Arc<ScopeSnapshot>> = self.funcs[index]
            .scopes
            .iter_mut()
            .map(ScopeFrame::shared_snapshot)
            .collect();
        let snap = Arc::new(self.build_parent_snapshot_from_scopes(index, scopes, origin_shift));
        if self.snapshot_cache.len() <= index {
            self.snapshot_cache
                .resize_with(index + 1, FuncSnapshotCache::default);
        }
        self.snapshot_cache[index].parent = Some(Arc::clone(&snap));
        snap
    }

    /// Saves what a function that mentions only `refs` can see of the functions around it. A copy
    /// of all their names for each function would grow with the square of the script.
    #[inline(never)]
    #[optimize(size)]
    pub(crate) fn capture_lazy_snapshot(&mut self, parent: usize) -> LazyCompilerSnapshot {
        let mut indices: SmallVec<[usize; 8]> = SmallVec::new();
        let mut cursor = Some(parent);
        while let Some(index) = cursor {
            indices.push(index);
            cursor = self.funcs.get(index).and_then(|ctx| ctx.parent);
        }
        for &index in &indices {
            if !self.funcs[index].const_scan_done {
                self.scan_owner_consts(index);
            }
        }
        let origin_shift = self.lazy_origin;
        let mut parents = Vec::with_capacity(indices.len());
        for &index in indices.iter().rev() {
            if self.funcs.get(index).is_some() {
                parents.push(self.capture_parent_snapshot(index, origin_shift));
            }
        }
        LazyCompilerSnapshot {
            parents,
            private_scopes: if self.private_scopes.iter().any(|frame| !frame.is_empty()) {
                self.private_scopes.clone()
            } else {
                Vec::new()
            },
            next_binding_id: self.next_binding_id,
        }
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
                frame.for_each_binding(|binding| {
                    let keep =
                        retains_binding(&binding) && (is_arrow || binding.atom != self.atom_this);
                    if keep && !out.contains(&binding.atom) {
                        out.push(binding.atom);
                    }
                });
            }
            cursor = ctx.parent;
        }
        Cow::Owned(out)
    }

    pub(crate) fn can_omit_snapshot(&self, parent: usize, refs: &[Atom], is_arrow: bool) -> bool {
        if self.private_scopes.iter().any(|frame| !frame.is_empty())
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
        _no_refs: bool,
        no_captures: bool,
    ) -> Option<Arc<LazyCompilerSnapshot>> {
        if no_captures && self.can_omit_snapshot(parent, refs, is_arrow) {
            return None;
        }
        let key = (self.lazy_origin, self.private_epoch);
        if let Some((origin, priv_ep, cached)) = self
            .snapshot_cache
            .get(parent)
            .and_then(|slot| slot.full.as_ref())
            && (*origin, *priv_ep) == key
        {
            let cached = Arc::clone(cached);
            #[cfg(test)]
            self.assert_full_cache_hit(parent, &cached);
            return Some(cached);
        }
        let snap = Arc::new(self.capture_lazy_snapshot(parent));
        if self.snapshot_cache.len() <= parent {
            self.snapshot_cache
                .resize_with(parent + 1, FuncSnapshotCache::default);
        }
        self.snapshot_cache[parent].full = Some((key.0, key.1, Arc::clone(&snap)));
        Some(snap)
    }

    pub(crate) fn restore_lazy_snapshot(&mut self, snapshot: &LazyCompilerSnapshot, origin: i64) {
        self.funcs.clear();
        self.snapshot_cache.clear();
        self.private_scopes = snapshot.private_scopes.clone();
        self.const_atoms.clear();
        self.next_binding_id = snapshot.next_binding_id.max(1);
        for (index, parent) in snapshot.parents.iter().enumerate() {
            let mut ctx = FuncCtx::new(index.checked_sub(1), parent.strict, false, Atom::INVALID);
            ctx.class_init = parent.class_init;
            ctx.super_call = parent.super_call;
            ctx.checks_uninitialized_this = parent.checks_uninitialized_this;
            ctx.this_initialized = parent.this_initialized;
            ctx.prove_this_initialized = parent.prove_this_initialized;
            let scopes: Vec<ScopeFrame> = parent
                .scopes
                .iter()
                .map(|frame| {
                    ScopeFrame::from_shared(Arc::clone(frame), index, parent.origin_shift, origin)
                })
                .collect();
            ctx.scopes = scopes;
            ctx.dynamic_scopes = parent.dynamic_scopes.to_vec();
            ctx.eval = parent.eval.clone();
            if !parent.const_regs.is_empty() {
                ctx.const_regs = parent.const_regs.clone();
                for &atom in &parent.const_atoms {
                    self.const_atoms.insert(atom);
                }
            }
            ctx.const_scan_done = parent.const_scan_done;
            ctx.func_scope = parent.func_scope;
            ctx.has_shared_scopes = true;
            ctx.ancestor_has_dynamic = index > 0
                && (self.funcs[index - 1].ancestor_has_dynamic
                    || !self.funcs[index - 1].dynamic_scopes.is_empty());
            self.funcs.push(Box::new(ctx));
            self.snapshot_cache.push(FuncSnapshotCache {
                parent: Some(Arc::clone(parent)),
                full: None,
                #[cfg(test)]
                restored_origin: Some(parent.origin_shift),
            });
        }
        self.cur = self.funcs.len().saturating_sub(1);
    }

    #[cfg(test)]
    fn assert_parent_cache_hit(
        &self,
        index: usize,
        origin_shift: i64,
        cached: &LazyParentSnapshot,
    ) {
        let ctx = &self.funcs[index];
        if let Some(restored_origin) = self
            .snapshot_cache
            .get(index)
            .and_then(|slot| slot.restored_origin)
        {
            assert_eq!(cached.origin_shift, restored_origin);
            assert_eq!(ctx.scopes.len(), cached.scopes.len());
            for (frame, cached_scope) in ctx.scopes.iter().zip(&cached.scopes) {
                assert!(
                    frame
                        .shared_arc()
                        .is_some_and(|arc| Arc::ptr_eq(arc, cached_scope))
                );
            }
            assert_eq!(ctx.strict, cached.strict);
            assert_eq!(ctx.class_init, cached.class_init);
            assert_eq!(ctx.super_call, cached.super_call);
            assert_eq!(
                ctx.dynamic_scopes.as_slice(),
                cached.dynamic_scopes.as_slice()
            );
            assert_eq!(ctx.eval, cached.eval);
            assert_eq!(ctx.const_regs, cached.const_regs);
            assert_eq!(ctx.const_scan_done, cached.const_scan_done);
            assert_eq!(ctx.func_scope, cached.func_scope);
            assert_eq!(
                ctx.checks_uninitialized_this,
                cached.checks_uninitialized_this
            );
            assert_eq!(ctx.this_initialized, cached.this_initialized);
            assert_eq!(ctx.prove_this_initialized, cached.prove_this_initialized);
            return;
        }
        let scopes: Vec<Arc<ScopeSnapshot>> = ctx
            .scopes
            .iter()
            .map(|frame| Arc::new(frame.build_snapshot_unchecked()))
            .collect();
        let fresh = self.build_parent_snapshot_from_scopes(index, scopes, origin_shift);
        assert_parent_eq(&fresh, cached);
    }

    #[cfg(test)]
    fn assert_full_cache_hit(&self, parent: usize, cached: &LazyCompilerSnapshot) {
        let mut indices: SmallVec<[usize; 8]> = SmallVec::new();
        let mut cursor = Some(parent);
        while let Some(index) = cursor {
            indices.push(index);
            cursor = self.funcs.get(index).and_then(|ctx| ctx.parent);
        }
        let mut fresh_parents = Vec::with_capacity(indices.len());
        for &index in indices.iter().rev() {
            let ctx = &self.funcs[index];
            let scopes: Vec<Arc<ScopeSnapshot>> = ctx
                .scopes
                .iter()
                .map(|frame| match frame.shared_arc() {
                    Some(arc) => Arc::clone(arc),
                    None => Arc::new(frame.build_snapshot_unchecked()),
                })
                .collect();
            let origin_shift = self
                .snapshot_cache
                .get(index)
                .and_then(|slot| slot.restored_origin)
                .unwrap_or(self.lazy_origin);
            fresh_parents.push(Arc::new(self.build_parent_snapshot_from_scopes(
                index,
                scopes,
                origin_shift,
            )));
        }
        let fresh = LazyCompilerSnapshot {
            parents: fresh_parents,
            private_scopes: if self.private_scopes.iter().any(|frame| !frame.is_empty()) {
                self.private_scopes.clone()
            } else {
                Vec::new()
            },
            next_binding_id: self.next_binding_id,
        };
        assert_eq!(fresh.parents.len(), cached.parents.len());
        for (fresh_parent, cached_parent) in fresh.parents.iter().zip(&cached.parents) {
            assert_parent_eq(fresh_parent, cached_parent);
        }
        assert_eq!(fresh.private_scopes, cached.private_scopes);
        assert!(fresh.next_binding_id >= cached.next_binding_id);
        assert!(cached.next_binding_id > max_binding_id_in(&cached.parents));
    }
}

#[cfg(test)]
fn assert_parent_eq(fresh: &LazyParentSnapshot, cached: &LazyParentSnapshot) {
    assert_eq!(fresh.strict, cached.strict);
    assert_eq!(fresh.class_init, cached.class_init);
    assert_eq!(fresh.super_call, cached.super_call);
    assert_eq!(fresh.dynamic_scopes, cached.dynamic_scopes);
    assert_eq!(fresh.eval, cached.eval);
    assert_eq!(fresh.const_regs, cached.const_regs);
    assert_eq!(fresh.const_atoms, cached.const_atoms);
    assert_eq!(fresh.const_scan_done, cached.const_scan_done);
    assert_eq!(fresh.func_scope, cached.func_scope);
    assert_eq!(
        fresh.checks_uninitialized_this,
        cached.checks_uninitialized_this
    );
    assert_eq!(fresh.this_initialized, cached.this_initialized);
    assert_eq!(fresh.prove_this_initialized, cached.prove_this_initialized);
    assert_eq!(fresh.origin_shift, cached.origin_shift);
    assert_eq!(fresh.scopes.len(), cached.scopes.len());
    for (fresh_scope, cached_scope) in fresh.scopes.iter().zip(&cached.scopes) {
        assert_eq!(fresh_scope.bindings, cached_scope.bindings);
        assert_eq!(fresh_scope.start_reg, cached_scope.start_reg);
        assert_eq!(fresh_scope.wide_start, cached_scope.wide_start);
        assert_eq!(fresh_scope.simple_catch, cached_scope.simple_catch);
        assert_eq!(fresh_scope.own_vars, cached_scope.own_vars);
    }
}

#[cfg(test)]
fn max_binding_id_in(parents: &[Arc<LazyParentSnapshot>]) -> u32 {
    let mut max = 0u32;
    for parent in parents {
        for scope in &parent.scopes {
            for binding in scope.bindings.iter() {
                max = max.max(binding.id);
            }
        }
    }
    max
}

#[cfg(test)]
#[path = "lazy_snapshot_tests.rs"]
mod tests;
