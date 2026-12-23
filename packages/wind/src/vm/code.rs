// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Collections that also free code. Only here, never on an allocation, can a chunk disappear, so
//! Rust code can use its number until it runs a script.

use super::Vm;
use crate::gc::{Code, GcStats, collect_with_code};
use crate::host::HostHooks;

impl Vm {
    /// Runs a full mark-sweep collection rooted at VM state.
    pub fn collect_garbage(&mut self, host: &mut dyn HostHooks<Vm>) -> GcStats {
        self.collect_all(host, true)
    }

    /// Does so because an embedder `asked`, or because it is due. The builtins are not complete
    /// while they are installed, so nothing is known about their code until then.
    pub(super) fn collect_all(&mut self, host: &mut dyn HostHooks<Vm>, asked: bool) -> GcStats {
        host.before_gc(self);
        self.source_tables.drop_unused();
        self.drop_unused_registers();
        if self.installing_builtins {
            let roots = self.collect_roots();
            if asked {
                return crate::gc::collect(&mut self.heap, &roots, host);
            }
            return crate::gc::collect_due(&mut self.heap, &roots, host);
        }
        let mut roots = Vec::new();
        self.visit_data_roots(&mut |value| roots.push(value));
        let code = Code {
            chunks: &mut self.chunks,
            lazy: &mut self.lazy_store,
            frames: &self.frames,
        };
        let stats = collect_with_code(&mut self.heap, &roots, host, asked, code);
        if stats.chunks_freed > 0 {
            self.private_names.forget_freed_code(&self.chunks);
        }
        if self.stored.drop_unused(&mut self.chunks) {
            let bytes = self.chunks.page_bytes();
            self.heap.external.set_code_bytes(bytes);
        }
        stats
    }

    /// Makes room before something is compiled. Loops do so at their back edge, but a timer that
    /// evaluates a string may never run one, and leaves its code behind each time.
    #[inline(never)]
    pub(crate) fn collect_if_due(&mut self, host: &mut dyn HostHooks<Vm>) {
        if self.installing_builtins {
            return;
        }
        // Only a full collection frees code. The stress build tests just that, and it has its
        // young ones before every allocation.
        if cfg!(feature = "gc_zeal") {
            self.collect_garbage(host);
        } else if self.heap.live_bytes() >= self.heap.gc_threshold() {
            self.collect_due(host);
        }
    }
}

#[cfg(test)]
#[path = "code_tests.rs"]
mod tests;
