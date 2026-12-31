// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Collections that also free code. Only here, never on an allocation, can a chunk disappear, so
//! Rust code can use its number until it runs a script.

use alloc::vec::Vec;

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
        #[cfg(any(test, debug_assertions))]
        if !asked {
            crate::host::assert_automatic_gc_host(host);
        }
        host.before_gc(self);
        self.source_tables.drop_unused();
        crate::builtins::regexp_cache::sweep_parsed_literals();
        self.drop_unused_registers();
        self.mark_frames_for_clear();
        if self.installing_builtins {
            let roots = self.collect_roots();
            let stats = if asked {
                crate::gc::collect(&mut self.heap, &roots, host)
            } else {
                crate::gc::collect_due(&mut self.heap, &roots, host)
            };
            #[cfg(any(test, debug_assertions))]
            self.assert_post_gc_registers();
            self.clear_collection_caches();
            return stats;
        }
        let mut roots = Vec::new();
        self.visit_data_roots(&mut |value| roots.push(value));
        let code = Code {
            chunks: &mut self.chunks,
            lazy: &mut self.lazy_store,
            frames: &self.frames,
        };
        let stats = collect_with_code(&mut self.heap, &roots, host, asked, code);
        #[cfg(any(test, debug_assertions))]
        self.assert_post_gc_registers();
        self.after_freed_code(&stats);
        self.adopt_texts();
        self.clear_collection_caches();
        stats
    }

    /// Clears every cache that a freed chunk invalidates. Runs before `adopt_texts` and
    /// `clear_collection_caches`, which both read the chunk table.
    pub(super) fn after_freed_code(&mut self, stats: &GcStats) {
        if stats.chunks_freed == 0 {
            return;
        }
        self.forget_freed_code();
    }

    /// The same clear, for a path whose collection freed chunks but reported no stats.
    pub(super) fn forget_freed_code(&mut self) {
        self.private_names.forget_freed_code(&self.chunks);
        self.call_cache.clear();
        self.proto_cache.clear_getters();
        if self.parked_gen.is_some() {
            super::iter::spill_parked(self);
        }
    }

    /// Hands the texts that outlived their strings to the table of chunks. Only that can tell
    /// when the last code with such a text is gone.
    pub(super) fn adopt_texts(&mut self) {
        let texts = self.heap.external.take_texts();
        if !texts.is_empty() {
            self.chunks.adopt_texts(texts);
            let bytes = self.chunks.page_bytes();
            self.heap.external.set_code_bytes(bytes);
        }
    }

    /// Makes room before something is compiled. Loops do so at their back edge, but a timer that
    /// evaluates a string may never run one, and leaves its code behind each time.
    #[inline(never)]
    pub(crate) fn collect_if_due(&mut self, host: &mut dyn HostHooks<Vm>, source_bytes: usize) {
        #[cfg(any(test, debug_assertions))]
        let _host_scope = crate::host::enter_host_scope(
            self.frames.is_empty() && !self.installing_builtins,
            host,
        );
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
        let owned = live.saturating_sub(self.heap.unmarked_bytes());
        let compile = source_bytes.saturating_mul(COMPILE_PRESSURE_FACTOR);
        if source_bytes >= MIN_PRE_COMPILE_FULL_BYTES
            && self.chunks.page_bytes() >= MIN_PRE_COMPILE_FULL_BYTES
            && self.heap.may_collect_before_compile(owned)
            && live.saturating_add(compile) >= self.heap.full_gc_threshold()
        {
            self.collect_all(host, false);
            self.heap.complete_sweep();
            self.heap.note_pre_compile_collection(live);
            return;
        }
        if live >= self.heap.effective_gc_threshold(live) {
            self.collect_due(host);
        }
    }
}

#[cfg(test)]
#[path = "code_tests.rs"]
mod tests;
