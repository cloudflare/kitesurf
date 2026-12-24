// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Capture and restore compiler ancestor state for lazy function compilation.

#![forbid(unsafe_code)]

use crate::atom::Atom;
use crate::compiler::emit::{Compiler, FuncCtx};
use crate::compiler::lazy::{LazyCompilerSnapshot, LazyParentSnapshot};
use crate::compiler::scope::{BindingKind, ScopeFrame};

impl<'a> Compiler<'a> {
    /// Saves what a function that mentions only `refs` can see of the functions around it. A copy
    /// of all their names for each function would grow with the square of the script.
    #[optimize(size)]
    pub(crate) fn capture_lazy_snapshot(
        &mut self,
        parent: usize,
        refs: &[Atom],
    ) -> LazyCompilerSnapshot {
        let mut indices: Vec<usize> = Vec::new();
        let mut cursor = Some(parent);
        while let Some(index) = cursor {
            indices.push(index);
            cursor = self.funcs.get(index).and_then(|ctx| ctx.parent);
        }
        for &index in &indices {
            self.scan_owner_consts(index);
        }
        let mut chain: Vec<&FuncCtx> = Vec::new();
        for &index in &indices {
            if let Some(ctx) = self.funcs.get(index) {
                chain.push(ctx);
            }
        }
        let mut parents = Vec::with_capacity(chain.len());
        for (new_index, ctx) in chain.iter().rev().enumerate() {
            let mut scopes = Vec::with_capacity(ctx.scopes.len());
            for frame in &ctx.scopes {
                let mut snapshot = frame.snapshot(refs);
                snapshot.bindings.retain(|binding| {
                    !binding.global
                        || matches!(
                            binding.kind,
                            BindingKind::Let
                                | BindingKind::Const
                                | BindingKind::FunctionName
                                | BindingKind::Class
                                | BindingKind::Function
                        )
                });
                snapshot.bindings.shrink_to_fit();
                for binding in &mut snapshot.bindings {
                    binding.owner = new_index;
                }
                scopes.push(snapshot);
            }
            let regs = scopes.iter().flat_map(|scope| &scope.bindings);
            let const_regs = regs
                .filter_map(|binding| Some((binding.reg, *ctx.const_regs.get(&binding.reg)?)))
                .collect();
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
        LazyCompilerSnapshot {
            parents,
            private_scopes: self.private_scopes.clone(),
            const_atoms: refs
                .iter()
                .copied()
                .filter(|atom| self.const_atoms.contains(atom))
                .collect(),
            next_binding_id: self.next_binding_id,
        }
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
            self.funcs.push(ctx);
        }
        self.cur = self.funcs.len().saturating_sub(1);
    }
}
