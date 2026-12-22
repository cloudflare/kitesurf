// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The collections that the interpreter starts itself. Embedders that ask for one get a full
//! collection, because they rely on dead host objects and weak references to be noticed.

use super::Vm;
use crate::gc::GcStats;
use crate::host::HostHooks;
use crate::value::Value;

impl Vm {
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
        let roots = self.collect_roots();
        self.chunks.constants_are_marked();
        roots
    }

    pub(crate) fn collect_young(&mut self, host: &mut dyn HostHooks<Vm>) -> GcStats {
        host.before_gc(self);
        // Both kinds of collection must see the same roots. What `roots_for_all` does to them
        // between these two steps, such as dropping unused registers, belongs here as well.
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
        self.chunks.visit_marked_constants(&mut add);
        #[cfg(test)]
        self.check_marked_constants();
        self.chunks.constants_are_marked();
        crate::gc::collect_young(&mut self.heap, &roots, host)
    }

    /// Fails for a young constant in a chunk that counts as marked. Nothing would keep it alive,
    /// even if this time something else does.
    #[cfg(test)]
    pub(super) fn check_marked_constants(&self) {
        self.chunks.visit_marked_constants(&mut |value| {
            let is_old = crate::gc::is_old(&self.heap, value);
            assert!(
                is_old,
                "the collector was not told of the constant {value:?}"
            );
        });
    }
}

// The gc_zeal build collects before every allocation, so a loop never finds a collection due
// there and never asks the embedder.
#[cfg(all(test, not(feature = "gc_zeal")))]
#[path = "collect_tests.rs"]
mod tests;
