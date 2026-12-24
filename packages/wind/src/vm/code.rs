// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Collections that also free code. Only here, never on an allocation, can a chunk disappear, so
//! Rust code can use its number until it runs a script.

use super::Vm;
use crate::gc::{Code, GcStats, collect_with_code};
use crate::host::HostHooks;

/// Scripts at least this long build a multi-megabyte syntax tree and bytecode slab.
/// Checking against `full_at` before parsing frees dead code from prior rounds first.
const MIN_PRE_COMPILE_FULL_BYTES: usize = 256 * 1024;
/// Peak parse, bytecode, and retained source text per byte of script input.
/// Measured syntax trees take about 10x input and compiled code plus text about 3-4x.
const COMPILE_PRESSURE_FACTOR: usize = 12;

impl Vm {
    /// Runs a full mark-sweep collection rooted at VM state.
    pub fn collect_garbage(&mut self, host: &mut dyn HostHooks<Vm>) -> GcStats {
        self.collect_all(host, true)
    }

    /// Does so because an embedder `asked`, or because it is due. The builtins are not complete
    /// while they are installed, so nothing is known about their code until then.
    pub(super) fn collect_all(&mut self, host: &mut dyn HostHooks<Vm>, asked: bool) -> GcStats {
        let before =
            (!self.installing_builtins).then(|| super::gc_probe::GcBefore::capture(self, true));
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
        if let Some(before) = before {
            before.finish(self, stats.chunks_freed);
        }
        stats
    }

    /// Makes room before something is compiled. Loops do so at their back edge, but a timer that
    /// evaluates a string may never run one, and leaves its code behind each time.
    #[inline(never)]
    pub(crate) fn collect_if_due(&mut self, host: &mut dyn HostHooks<Vm>, source_bytes: usize) {
        if self.installing_builtins {
            return;
        }
        // Only a full collection frees code. The stress build tests just that, and it has its
        // young ones before every allocation.
        if cfg!(feature = "gc_zeal") {
            self.collect_garbage(host);
            return;
        }
        let live = self.heap.live_bytes();
        let owned = live.saturating_sub(self.heap.external.bytes());
        let compile = source_bytes.saturating_mul(COMPILE_PRESSURE_FACTOR);
        let pre_full = source_bytes >= MIN_PRE_COMPILE_FULL_BYTES
            && self.chunks.page_bytes() >= MIN_PRE_COMPILE_FULL_BYTES
            && self.heap.may_collect_before_compile(owned)
            && live.saturating_add(compile) >= self.heap.full_gc_threshold();
        let due = live >= self.heap.gc_threshold();
        let action = if pre_full {
            "pre_full"
        } else if due && self.heap.wants_full_collection() {
            "due_full"
        } else if due {
            "due_young"
        } else {
            "none"
        };
        super::gc_probe::note_compile(self, source_bytes, action);
        if pre_full {
            let _guard = super::gc_probe::SiteGuard::enter("pre_full");
            self.collect_all(host, false);
            self.heap.note_pre_compile_collection(live);
            super::gc_probe::update_last_compile_after(self.heap.compile_after());
            return;
        }
        if due {
            let _guard = super::gc_probe::SiteGuard::enter("due_compile");
            self.collect_due(host);
        }
    }
}

#[cfg(test)]
#[path = "code_tests.rs"]
mod tests;
