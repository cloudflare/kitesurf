// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The collections that the interpreter starts itself. Embedders that ask for one get a full
//! collection, because they rely on dead host objects and weak references to be noticed.

use super::Vm;
use super::frame::MAX_CALL_DEPTH;
use crate::gc::GcStats;
use crate::host::HostHooks;
use crate::value::Value;

#[cfg(test)]
mod tests;

impl Vm {
    /// Notices a due collection where a function is called, as recursive code never jumps back.
    /// Like at a jump, everything that is still needed has to be in registers or roots.
    #[inline(always)]
    pub(crate) fn safe_point(&mut self, host: &mut dyn HostHooks<Vm>) {
        if self.heap.call_limit() == 0 {
            self.look_at_heap(host);
        }
    }

    #[cold]
    #[inline(never)]
    fn look_at_heap(&mut self, host: &mut dyn HostHooks<Vm>) {
        self.heap.strings.call_limit = MAX_CALL_DEPTH;
        if self.heap.live_bytes() >= self.heap.gc_threshold() {
            self.collect_due(host);
        }
    }

    /// Makes room for new objects. Usually it is enough to look at the young ones.
    pub(crate) fn collect_due(&mut self, host: &mut dyn HostHooks<Vm>) -> GcStats {
        if !self.heap.wants_full_collection() {
            return self.collect_young(host);
        }
        let roots = self.roots_for_all(host);
        crate::gc::collect_due(&mut self.heap, &roots, host)
    }

    /// Prepares for a full collection. Every kind of collection has to do the same before it.
    pub(super) fn roots_for_all(&mut self, host: &mut dyn HostHooks<Vm>) -> Vec<Value> {
        host.before_gc(self);
        self.drop_unused_registers();
        let roots = self.collect_roots();
        self.chunks.constants_are_marked();
        roots
    }

    pub(crate) fn collect_young(&mut self, host: &mut dyn HostHooks<Vm>) -> GcStats {
        host.before_gc(self);
        self.drop_unused_registers();
        let mut roots = Vec::new();
        let mut add = |value| {
            // Test builds follow the old roots too, to check that nothing was freed too early.
            // Otherwise they would only be queued to find out that they are old.
            if cfg!(test) || !self.heap.is_settled(value) {
                roots.push(value);
            }
        };
        self.visit_roots(&mut add);
        self.chunks.visit_new_constants(&mut add);
        #[cfg(test)]
        self.chunks.visit_marked_constants(&mut |value| {
            let is_old = crate::gc::is_old(&self.heap, value);
            assert!(
                is_old,
                "the collector was not told of the constant {value:?}"
            );
            add(value);
        });
        self.chunks.constants_are_marked();
        crate::gc::collect_young(&mut self.heap, &roots, host)
    }
}

// The gc_zeal build collects before every allocation, so a loop never finds a collection due
// there and never asks the embedder.
#[cfg(all(test, not(feature = "gc_zeal")))]
#[path = "collect_tests.rs"]
mod moved_register_tests;
