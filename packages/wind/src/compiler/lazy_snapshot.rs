// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Capture and restore compiler ancestor state for lazy function compilation.

#![forbid(unsafe_code)]

use crate::atom::Atom;
use crate::compiler::emit::{Compiler, FuncCtx, FuncSnapshotCache, const_reg, set_const_reg};
use crate::compiler::lazy::{LazyCompilerSnapshot, LazyParentSnapshot};

        let mut const_regs: Vec<(u8, crate::value::Value)> = Vec::new();
        let mut const_atoms: SmallVec<[Atom; 8]> = SmallVec::new();
                    let Some(value) = const_reg(&ctx.const_regs, binding.reg) else {
                    set_const_reg(&mut const_regs, binding.reg, value);
    /// Saves what a function that mentions only `refs` can see of the functions around it. A copy
    /// of all their names for each function would grow with the square of the script.
    #[optimize(size)]
        let mut cursor = Some(parent);
        while let Some(index) = cursor {
            indices.push(index);
            cursor = self.funcs.get(index).and_then(|ctx| ctx.parent);
        }
        for &index in &indices {
        }
            }
        }
        LazyCompilerSnapshot {
            parents,
            next_binding_id: self.next_binding_id,
        }
    }

    pub(crate) fn restore_lazy_snapshot(&mut self, snapshot: &LazyCompilerSnapshot, origin: i64) {
        self.funcs.clear();
        self.private_scopes = snapshot.private_scopes.clone();
        self.next_binding_id = snapshot.next_binding_id.max(1);
        for (index, parent) in snapshot.parents.iter().enumerate() {
            let mut ctx = FuncCtx::new(index.checked_sub(1), parent.strict, false, Atom::INVALID);
            ctx.class_init = parent.class_init;
            ctx.checks_uninitialized_this = parent.checks_uninitialized_this;
            ctx.this_initialized = parent.this_initialized;
            ctx.prove_this_initialized = parent.prove_this_initialized;
                .scopes
                .iter()
                })
                .collect();
            ctx.scopes = scopes;
            ctx.dynamic_scopes = parent.dynamic_scopes.to_vec();
            ctx.eval = parent.eval.clone();
            ctx.const_scan_done = parent.const_scan_done;
            ctx.func_scope = parent.func_scope;
        }
        self.cur = self.funcs.len().saturating_sub(1);
    }
}
