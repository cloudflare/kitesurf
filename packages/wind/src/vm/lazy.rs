// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Deferred script compilation controls and first-call compilation helpers.


use super::{OpResult, Vm, exception};

impl Vm {
    /// Shared so the bench crate and the nesting test run the same parser path as pages.
    /// Enables deferred function compilation for scripts compiled by this VM.
    pub fn enable_lazy_compilation(&mut self, min_bytes: u32) {
        let policy = LazyPolicy {
            min_bytes,
            force: false,
        };
        self.lazy_policy = policy;
        self.lazy_enabled = true;
        self.lazy_store.policy = policy;
    }

    /// Defers every eligible function, ignoring size and immediate calls.
    pub fn enable_lazy_compilation_forced(&mut self) {
        let policy = LazyPolicy {
            min_bytes: 0,
            force: true,
        };
        self.lazy_policy = policy;
        self.lazy_enabled = true;
        self.lazy_store.policy = policy;
    }

    /// Returns true when script compilation defers functions.
    pub fn lazy_compilation_enabled(&self) -> bool {
        self.lazy_enabled
    }

    /// Compiles a classic script without executing it, optionally tagging its URL.
    pub fn compile_script_deferred(
        &mut self,
        source: &str,
        url: Option<&str>,
    ) -> Result<ChunkId, JsError> {
        self.check_runnable()?;
        let mut guard = self.begin_critical_section();
        let vm = guard.vm();
        let first = vm.chunks.mark();
        let compiled = crate::compiler::lazy_store::compile_script_source(vm, source);
        if compiled.is_ok()
            && let Some(url) = url
        {
            vm.set_source_url(first, url);
        }
        guard.disarm();
        compiled
    }

    /// Returns `(lazy entries created, compiled at first call, compiled source bytes)`.
    pub fn lazy_run_stats(&self) -> (u64, u64, u64) {
        (
            self.lazy_store.created,
            self.lazy_compiled,
            self.lazy_compiled_bytes,
        )
    }

    /// Returns retained lazy-entry and snapshot memory for measurement.
    pub fn lazy_mem_stats(&self) -> LazyMemStats {
        self.lazy_store.mem_stats()
    }

    }
}

/// Compiles one classic script, choosing the lazy or full AST path.
pub(crate) fn compile_script_chunk(vm: &mut Vm, source: &str) -> Result<ChunkId, JsError> {
    if vm.lazy_enabled && !vm.installing_builtins {
        return crate::compiler::lazy_store::compile_script_source(vm, source);
    }
    let chunk = crate::compiler::compile_script(
        &program,
        &mut vm.heap,
        &mut vm.atoms,
        &mut vm.chunks,
        false,
    )?;
    if !vm.installing_builtins {
    }
    Ok(chunk)
}

#[cold]
#[inline(never)]
    }
}

#[cfg(test)]
#[path = "lazy_tests.rs"]
mod tests;
