// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The collections that the interpreter starts itself. Embedders that ask for one get a full
//! collection, because they rely on dead host objects and weak references to be noticed.

use super::Vm;
use crate::gc::GcStats;
use crate::gc::steps::{self, Progress};
use crate::host::HostHooks;
use crate::value::Value;

impl Vm {
    /// Makes room for new objects. Usually it is enough to look at the young ones, and otherwise
    /// this only does a part of the work each time.
    #[cold]
    #[inline(never)]
    pub(crate) fn collect_due(&mut self, host: &mut dyn HostHooks<Vm>) -> GcStats {
        if self.heap.is_sweeping() {
            self.heap.sweep_step();
            return GcStats::default();
        }
        if let Some(count) = self.heap.next_step() {
            return self.mark_some(host, count);
        }
        if !self.heap.wants_full_collection() {
            let roots = self.roots_of_young(host);
            return crate::gc::mark_young(&mut self.heap, &roots, host);
        }
        let Some(limit) = self.heap.limit_of_steps() else {
            return self.collect_garbage(host);
        };
        self.start_marking(limit);
        GcStats::default()
    }

    #[cfg(test)]
    pub(crate) fn collect_young(&mut self, host: &mut dyn HostHooks<Vm>) -> GcStats {
        // Only tests ask for this while marking is under way, and they expect that everything
        // young without a reference is gone afterwards.
        if self.heap.marking.is_some() {
            return self.collect_garbage(host);
        }
        let roots = self.roots_of_young(host);
        crate::gc::collect_young(&mut self.heap, &roots, host)
    }

    fn roots_of_young(&mut self, host: &mut dyn HostHooks<Vm>) -> Vec<Value> {
        host.before_gc(self);
        self.drop_unused_registers();
        self.unmarked_roots()
    }

    pub(crate) fn start_marking(&mut self, limit: usize) {
        let roots = self.collect_roots();
        steps::start(&mut self.heap, &roots, limit);
    }

    /// Follows `count` references for the full collection that has begun. If that was the rest of
    /// them, this also ends the collection and returns what it did.
    pub(crate) fn mark_some(&mut self, host: &mut dyn HostHooks<Vm>, count: usize) -> GcStats {
        match steps::advance(&mut self.heap, count) {
            Progress::More => {}
            Progress::NeedsRoots => {
                let roots = self.unmarked_roots();
                steps::next_round(&mut self.heap, &roots);
            }
            Progress::CanFinish => return self.finish_marking(host),
        }
        GcStats::default()
    }

    fn finish_marking(&mut self, host: &mut dyn HostHooks<Vm>) -> GcStats {
        host.before_gc(self);
        self.drop_unused_registers();
        let roots = self.unmarked_roots();
        steps::finish(&mut self.heap, &roots, host)
    }

    /// Test builds follow the marked roots too, to check that nothing is freed too early. Otherwise
    /// they would only be queued to find out that they have a mark.
    fn unmarked_roots(&self) -> Vec<Value> {
        let mut roots = Vec::new();
        self.visit_roots(&mut |value| {
            if cfg!(test) || !self.heap.is_settled(value) {
                roots.push(value);
            }
        });
        roots
    }
}
